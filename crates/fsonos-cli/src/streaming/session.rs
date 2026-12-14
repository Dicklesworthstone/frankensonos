//! Local control of one live capture, separate from its audio listener.
//! Only the owning process performs cleanup. A stop receipt acknowledges
//! cooperative cancellation, never restoration or successful process exit.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

mod storage;
mod wire;

const VERSION: u8 = 1;
const POLL: Duration = Duration::from_millis(25);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Preparing,
    Streaming,
    Stopping,
    Completed,
    Failed,
    /// The local process could not be observed; its cleanup is unknown.
    Unavailable,
}

impl Phase {
    fn finished(self) -> bool {
        matches!(self, Self::Completed | Self::Failed)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub playback_attempted: bool,
    pub playback_restored: Option<bool>,
    pub restoration_detail: Option<String>,
    pub errors: Vec<String>,
}

impl Outcome {
    fn bound(&mut self) {
        if let Some(detail) = &mut self.restoration_detail {
            shorten(detail, 2_048);
        }
        for error in &mut self.errors {
            shorten(error, 1_024);
        }
        if self.errors.len() > 16 {
            self.errors.truncate(15);
            self.errors.push("additional cleanup errors omitted".into());
        }
    }
}

fn shorten(text: &mut String, limit: usize) {
    if text.len() > limit {
        let mut end = limit;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("...");
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub id: String,
    pub room: String,
    pub phase: Phase,
    pub process_id: u32,
    pub started_at: u64,
    pub stop_requested: bool,
    pub outcome: Option<Outcome>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    endpoint: SocketAddr,
    token: String,
    status: Status,
}

impl Record {
    fn validate(&self, id: &str) -> io::Result<()> {
        if self.version != VERSION
            || self.status.id != id
            || !valid_id(id)
            || !valid_id(&self.token)
            || self.token == id
            || self.endpoint.ip() != Ipv4Addr::LOCALHOST
            || self.endpoint.port() == 0
            || self.status.room.is_empty()
            || self.status.room.len() > 1_024
            || self.status.phase == Phase::Unavailable
            || self.status.phase.finished() != self.status.outcome.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid local stream session record",
            ));
        }
        Ok(())
    }
}

fn valid_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn poisoned<T>(_: std::sync::PoisonError<T>) -> io::Error {
    io::Error::other("local stream session state poisoned")
}

struct Shared {
    path: PathBuf,
    record: Mutex<Record>,
    cancel: Arc<AtomicBool>,
    closed: AtomicBool,
}

impl Shared {
    fn snapshot(&self) -> io::Result<Status> {
        let mut record = self.record.lock().map_err(poisoned)?;
        if self.cancel.load(Ordering::Acquire) && !record.status.stop_requested {
            record.status.stop_requested = true;
            if !record.status.phase.finished() {
                record.status.phase = Phase::Stopping;
            }
            storage::replace(&self.path, &record)?;
        }
        Ok(record.status.clone())
    }

    fn phase(&self, phase: Phase) -> io::Result<()> {
        let mut record = self.record.lock().map_err(poisoned)?;
        if record.status.phase.finished() {
            return Err(invalid("stream session already finished"));
        }
        record.status.stop_requested |= self.cancel.load(Ordering::Acquire);
        record.status.phase = if record.status.stop_requested {
            Phase::Stopping
        } else {
            phase
        };
        storage::replace(&self.path, &record)
    }

    fn request_stop(&self) -> io::Result<Status> {
        let mut record = self.record.lock().map_err(poisoned)?;
        if !record.status.phase.finished() {
            self.cancel.store(true, Ordering::Release);
            record.status.stop_requested = true;
            record.status.phase = Phase::Stopping;
            storage::replace(&self.path, &record)?;
        }
        Ok(record.status.clone())
    }
}

/// A private control endpoint, kept alive throughout playback restoration.
pub struct Session {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl Session {
    pub fn start(
        data_dir: &Path,
        id: String,
        token: String,
        room: String,
        stop: Arc<AtomicBool>,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let record = Record {
            version: VERSION,
            endpoint: listener.local_addr()?,
            token,
            status: Status {
                id,
                room,
                phase: if stop.load(Ordering::Acquire) {
                    Phase::Stopping
                } else {
                    Phase::Preparing
                },
                process_id: std::process::id(),
                started_at: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(io::Error::other)?
                    .as_secs(),
                stop_requested: stop.load(Ordering::Acquire),
                outcome: None,
            },
        };
        record.validate(&record.status.id)?;
        let path = storage::create(data_dir, &record)?;
        let shared = Arc::new(Shared {
            path,
            record: Mutex::new(record),
            cancel: stop,
            closed: AtomicBool::new(false),
        });
        let mut session = Self {
            shared,
            worker: None,
        };
        let worker = Arc::clone(&session.shared);
        session.worker = Some(
            thread::Builder::new()
                .name("stream-control".into())
                .spawn(move || serve(&listener, &worker))?,
        );
        Ok(session)
    }

    pub fn streaming(&self) -> io::Result<()> {
        self.shared.phase(Phase::Streaming)
    }

    pub fn stopping(&self) -> io::Result<()> {
        self.shared.phase(Phase::Stopping)
    }

    pub fn finish(&mut self, mut outcome: Outcome) -> io::Result<Status> {
        outcome.bound();
        let status = {
            let mut record = self.shared.record.lock().map_err(poisoned)?;
            if !record.status.phase.finished() {
                record.status.phase = if outcome.errors.is_empty() {
                    Phase::Completed
                } else {
                    Phase::Failed
                };
                record.status.stop_requested |= self.shared.cancel.load(Ordering::Acquire);
                record.status.outcome = Some(outcome);
            }
            storage::replace(&self.shared.path, &record)?;
            record.status.clone()
        };
        self.close();
        Ok(status)
    }

    fn close(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // A panic or early exit cannot establish whether Play was dispatched.
        // Keep the last live record: later reads report an unavailable process
        // with no outcome, instead of inventing a restoration receipt.
        self.close();
    }
}

fn serve(listener: &TcpListener, shared: &Shared) {
    while !shared.closed.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((peer, address)) if address.ip().is_loopback() => {
                let _ = wire::serve(peer, shared);
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => thread::sleep(POLL),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

/// Inspect an exact session without consulting or signalling a process id.
pub fn status(data_dir: &Path, id: &str) -> io::Result<Status> {
    let (path, record) = storage::read(data_dir, id)?;
    wire::observe(&path, &record, std::time::Instant::now() + REQUEST_TIMEOUT)
}

/// Request cooperative cancellation. A missing acknowledgement is an error,
/// even when the process might already have accepted the request.
pub fn stop(data_dir: &Path, id: &str) -> io::Result<Status> {
    let (_, record) = storage::read(data_dir, id)?;
    if record.status.phase.finished() {
        return Ok(record.status);
    }
    wire::request(
        &record,
        wire::Action::Stop,
        std::time::Instant::now() + REQUEST_TIMEOUT,
    )
}

/// Inspect the retained local sessions, newest first.
pub fn list(data_dir: &Path) -> io::Result<Vec<Status>> {
    let mut records = storage::list(data_dir)?;
    records.sort_by(|(_, a), (_, b)| {
        b.status
            .started_at
            .cmp(&a.status.started_at)
            .then_with(|| a.status.id.cmp(&b.status.id))
    });
    let deadline = std::time::Instant::now() + REQUEST_TIMEOUT;
    records
        .into_iter()
        .map(|(path, record)| wire::observe(&path, &record, deadline))
        .collect()
}

#[cfg(test)]
mod tests;
