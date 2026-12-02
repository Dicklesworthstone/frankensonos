//! Read-only media delivery for the registered announcement clips. Range
//! offsets are resolved against one opened file; partial requests never load
//! the complete clip, and HEAD never reads its contents.

use super::MediaFiles;
use asupersync::http::h1::types::{Method, Request, Response};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;

pub(super) fn serve(files: &MediaFiles, request: &Request) -> Response {
    let path = request.uri.split(['?', '#']).next().unwrap_or_default();
    let path = path
        .strip_prefix("/media/")
        .filter(|name| !name.is_empty() && !name.contains('/'))
        .and_then(|name| files(name));
    let Some(path) = path else {
        return missing();
    };
    let Ok(mut file) = File::open(&path) else {
        return missing();
    };
    let Ok(metadata) = file.metadata() else {
        return missing();
    };
    if !metadata.is_file() {
        return missing();
    }
    let length = metadata.len();
    let kind = match path.extension().and_then(|extension| extension.to_str()) {
        Some(extension) if extension.eq_ignore_ascii_case("wav") => "audio/wav",
        _ => "application/octet-stream",
    };
    let head = matches!(request.method, Method::Head);
    let range = match requested_range(request, length) {
        Ok(range) => range,
        Err(()) => {
            return Response::new(416, "Range Not Satisfiable", Vec::new())
                .with_header("Accept-Ranges", "bytes")
                .with_header("Content-Range", format!("bytes */{length}"));
        }
    };
    let selected = range.clone().unwrap_or(0..length);
    let count = selected.end - selected.start;
    let mut body = Vec::new();
    if !head {
        let Ok(count) = usize::try_from(count) else {
            return unavailable();
        };
        if body.try_reserve_exact(count).is_err() {
            return unavailable();
        }
        body.resize(count, 0);
        if file.seek(SeekFrom::Start(selected.start)).is_err()
            || file.read_exact(&mut body).is_err()
        {
            // A removed/truncated file cannot become a successful partial clip.
            return missing();
        }
    }
    let (status, reason) = if range.is_some() {
        (206, "Partial Content")
    } else {
        (200, "OK")
    };
    let mut response = Response::new(status, reason, body)
        .with_header("Content-Type", kind)
        .with_header("Content-Length", count.to_string())
        .with_header("Accept-Ranges", "bytes");
    if let Some(range) = range {
        response = response.with_header(
            "Content-Range",
            format!("bytes {}-{}/{length}", range.start, range.end - 1),
        );
    }
    response
}

fn missing() -> Response {
    Response::new(404, "Not Found", Vec::new())
}

fn unavailable() -> Response {
    Response::new(503, "Service Unavailable", Vec::new())
}

/// RFC 9110 §§9.3.2, 13.1.5 and 14: only GET has range semantics. We have no
/// strong validator for If-Range, so it cannot establish that a cached prefix
/// still belongs to this file. Unsupported units and multipart ranges use the
/// permitted full-response fallback rather than silently selecting one part.
fn requested_range(request: &Request, length: u64) -> Result<Option<Range<u64>>, ()> {
    if !matches!(request.method, Method::Get)
        || length == 0
        || request
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("If-Range"))
    {
        return Ok(None);
    }
    let mut headers = request
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("Range"));
    let Some((_, value)) = headers.next() else {
        return Ok(None);
    };
    if headers.next().is_some() {
        return Ok(None);
    }
    let Some((unit, value)) = value.trim().split_once('=') else {
        return Ok(None);
    };
    if !unit.eq_ignore_ascii_case("bytes") || value.contains(',') {
        return Ok(None);
    }
    let (start, end) = value.trim().split_once('-').ok_or(())?;
    if start.is_empty() {
        let suffix = decimal(end)?;
        if suffix == 0 {
            return Err(());
        }
        return Ok(Some(length.saturating_sub(suffix)..length));
    }
    let start = decimal(start)?;
    let end = if end.is_empty() {
        length - 1
    } else {
        decimal(end)?
    };
    if start >= length || end < start {
        return Err(());
    }
    Ok(Some(start..end.min(length - 1) + 1))
}

/// Range numerals are unbounded by the protocol. Saturation retains their
/// meaning: a huge start is past EOF; a huge end or suffix includes the end.
fn decimal(value: &str) -> Result<u64, ()> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(());
    }
    Ok(value.bytes().fold(0_u64, |number, digit| {
        number
            .saturating_mul(10)
            .saturating_add(u64::from(digit - b'0'))
    }))
}
