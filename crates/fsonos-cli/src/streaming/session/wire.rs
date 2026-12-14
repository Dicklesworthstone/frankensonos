//! One authenticated request per connection, with a shared absolute deadline.

use std::io::{self, Read as _, Write as _};
use std::net::TcpStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::{POLL, Phase, REQUEST_TIMEOUT, Record, Shared, Status, VERSION, invalid, storage};

const MAX_FRAME: usize = 128 * 1_024;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Action {
    Status,
    Stop,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u8,
    id: String,
    token: String,
    action: Action,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    version: u8,
    id: String,
    token: String,
    status: Status,
}

fn remaining(deadline: Instant, closed: Option<&AtomicBool>) -> io::Result<Duration> {
    if closed.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "stream control closed",
        ));
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "stream control timed out",
        ));
    }
    Ok(remaining)
}

fn read<T: DeserializeOwned>(
    peer: &mut TcpStream,
    deadline: Instant,
    closed: Option<&AtomicBool>,
) -> io::Result<T> {
    let mut data = Vec::new();
    let mut buffer = [0; 2_048];
    loop {
        peer.set_read_timeout(Some(remaining(deadline, closed)?.min(POLL)))?;
        let size = match peer.read(&mut buffer) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "stream control closed",
                ));
            }
            Ok(size) => size,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        if data.len() + size > MAX_FRAME {
            return Err(invalid("stream control message exceeds its size limit"));
        }
        if let Some(end) = buffer[..size].iter().position(|byte| *byte == b'\n') {
            if end + 1 != size {
                return Err(invalid("stream control accepts one message per connection"));
            }
            data.extend_from_slice(&buffer[..end]);
            return serde_json::from_slice(&data).map_err(io::Error::other);
        }
        data.extend_from_slice(&buffer[..size]);
    }
}

fn write<T: Serialize>(
    peer: &mut TcpStream,
    value: &T,
    deadline: Instant,
    closed: Option<&AtomicBool>,
) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    bytes.push(b'\n');
    if bytes.len() > MAX_FRAME {
        return Err(invalid("stream control message exceeds its size limit"));
    }
    let mut offset = 0;
    while offset < bytes.len() {
        peer.set_write_timeout(Some(remaining(deadline, closed)?.min(POLL)))?;
        match peer.write(&bytes[offset..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "stream control closed",
                ));
            }
            Ok(size) => offset += size,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(super) fn serve(mut peer: TcpStream, shared: &Shared) -> io::Result<()> {
    // Accepted sockets inherit nonblocking mode on macOS.
    peer.set_nonblocking(false)?;
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let request: Request = read(&mut peer, deadline, Some(&shared.closed))?;
    let (id, token) = {
        let record = shared.record.lock().map_err(super::poisoned)?;
        if request.version != VERSION
            || request.id != record.status.id
            || request.token != record.token
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unknown stream session",
            ));
        }
        (record.status.id.clone(), record.token.clone())
    };
    // An expired or abandoned request must not trigger a late cancellation.
    remaining(deadline, Some(&shared.closed))?;
    let status = match request.action {
        Action::Status => shared.snapshot()?,
        Action::Stop => shared.request_stop()?,
    };
    write(
        &mut peer,
        &Response {
            version: VERSION,
            id,
            token,
            status,
        },
        deadline,
        Some(&shared.closed),
    )
}

pub(super) fn request(record: &Record, action: Action, deadline: Instant) -> io::Result<Status> {
    let mut peer = TcpStream::connect_timeout(&record.endpoint, remaining(deadline, None)?)?;
    write(
        &mut peer,
        &Request {
            version: VERSION,
            id: record.status.id.clone(),
            token: record.token.clone(),
            action,
        },
        deadline,
        None,
    )?;
    let response: Response = read(&mut peer, deadline, None)?;
    if response.version != VERSION
        || response.id != record.status.id
        || response.token != record.token
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "stream control identity mismatch",
        ));
    }
    let observed = Record {
        status: response.status,
        ..record.clone()
    };
    observed.validate(&record.status.id)?;
    if !storage::same_session(record, &observed) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "stream process identity mismatch",
        ));
    }
    Ok(observed.status)
}

pub(super) fn observe(path: &Path, record: &Record, deadline: Instant) -> io::Result<Status> {
    if record.status.phase.finished() {
        return Ok(record.status.clone());
    }
    if let Ok(observed) = request(record, Action::Status, deadline) {
        return Ok(observed);
    }
    // The owner can finish between reading its record and reaching its socket.
    let current = storage::load(path, &record.status.id)?;
    if !storage::same_session(record, &current) {
        return Err(io::Error::other("stream session identity changed"));
    }
    if current.status.phase.finished() {
        return Ok(current.status);
    }
    Ok(Status {
        phase: Phase::Unavailable,
        outcome: None,
        ..current.status
    })
}
