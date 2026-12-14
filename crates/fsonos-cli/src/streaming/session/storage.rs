//! Private bounded session records. Control credentials never enter public DTOs.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use super::{Record, invalid, valid_id};

const MAX_RECORD: u64 = 128 * 1_024;
const MAX_RECORDS: usize = 256;

fn private(metadata: &fs::Metadata, directory: bool) -> io::Result<()> {
    if metadata.file_type().is_symlink()
        || if directory {
            !metadata.is_dir()
        } else {
            !metadata.is_file()
        }
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "stream session storage must use ordinary private files and directories",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        if metadata.permissions().mode() & 0o077 != 0 || (!directory && metadata.nlink() != 1) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "stream session storage is accessible to another user",
            ));
        }
    }
    Ok(())
}

fn directory(data_dir: &Path, create: bool) -> io::Result<PathBuf> {
    let path = data_dir.join("streams");
    if create {
        fs::create_dir_all(data_dir)?;
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        match builder.create(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    private(&fs::symlink_metadata(&path)?, true)?;
    Ok(path)
}

fn encode(record: &Record) -> io::Result<Vec<u8>> {
    let data = serde_json::to_vec(record).map_err(io::Error::other)?;
    if u64::try_from(data.len()).map_err(io::Error::other)? > MAX_RECORD {
        return Err(invalid("stream session record exceeds its size limit"));
    }
    Ok(data)
}

fn new_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
}

struct Pending(PathBuf);

impl Drop for Pending {
    fn drop(&mut self) {
        // This name was reserved with create_new and belongs to this write.
        let _ = fs::remove_file(&self.0);
    }
}

pub(super) fn create(data_dir: &Path, record: &Record) -> io::Result<PathBuf> {
    let bytes = encode(record)?;
    let path = directory(data_dir, true)?.join(format!("{}.json", record.status.id));
    let mut file = new_file(&path)?;
    if let Err(error) = file.write_all(&bytes).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(&path);
        return Err(error);
    }
    sync_parent(&path)?;
    Ok(path)
}

pub(super) fn load(path: &Path, id: &str) -> io::Result<Record> {
    let before = fs::symlink_metadata(path)?;
    private(&before, false)?;
    if before.len() > MAX_RECORD {
        return Err(invalid("stream session record exceeds its size limit"));
    }
    let file = File::open(path)?;
    let opened = file.metadata()?;
    private(&opened, false)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if before.dev() != opened.dev() || before.ino() != opened.ino() {
            return Err(io::Error::other(
                "stream session record changed while opening",
            ));
        }
    }
    let mut bytes = Vec::new();
    file.take(MAX_RECORD + 1).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_err(io::Error::other)? > MAX_RECORD {
        return Err(invalid("stream session record exceeds its size limit"));
    }
    let record: Record = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    record.validate(id)?;
    Ok(record)
}

pub(super) fn read(data_dir: &Path, id: &str) -> io::Result<(PathBuf, Record)> {
    if !valid_id(id) {
        return Err(invalid(
            "stream session id must contain 32 lowercase hex digits",
        ));
    }
    let path = directory(data_dir, false)?.join(format!("{id}.json"));
    let record = load(&path, id)?;
    Ok((path, record))
}

pub(super) fn same_session(a: &Record, b: &Record) -> bool {
    a.version == b.version
        && a.endpoint == b.endpoint
        && a.token == b.token
        && a.status.id == b.status.id
        && a.status.room == b.status.room
        && a.status.process_id == b.status.process_id
        && a.status.started_at == b.status.started_at
}

pub(super) fn replace(path: &Path, record: &Record) -> io::Result<()> {
    private(
        &fs::symlink_metadata(
            path.parent()
                .ok_or_else(|| invalid("missing session directory"))?,
        )?,
        true,
    )?;
    let current = load(path, &record.status.id)?;
    if !same_session(&current, record) {
        return Err(io::Error::other("stream session identity changed"));
    }
    let bytes = encode(record)?;
    let temporary = path.with_extension("next");
    let mut file = new_file(&temporary)?;
    let pending = Pending(temporary);
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::rename(&pending.0, path)?;
    sync_parent(path)
}

fn sync_parent(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(
        path.parent()
            .ok_or_else(|| invalid("missing session directory"))?,
    )?
    .sync_all()?;
    Ok(())
}

pub(super) fn list(data_dir: &Path) -> io::Result<Vec<(PathBuf, Record)>> {
    let path = match directory(data_dir, false) {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut records = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
            continue;
        };
        if !valid_id(id) {
            continue;
        }
        if records.len() == MAX_RECORDS {
            return Err(invalid(
                "too many retained streams to list; inspect an exact session id",
            ));
        }
        records.push((entry.path(), load(&entry.path(), id)?));
    }
    Ok(records)
}
