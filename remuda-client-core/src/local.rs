//! Bounded request and response framing over the local daemon connection.

use crate::ipc::{self, Stream, TryClone};
use crate::reply_limit::max_reply_wire_bytes;
use remuda_core::protocol::{Request, Response};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;

pub const EMPTY_REPLY_ERROR: &str = "the daemon hung up without answering";

/// Send one request with a bounded wait for its local daemon reply. Waking the
/// cloned stream interrupts the worker's pending read on Unix and Windows.
pub fn request_with_timeout(
    build: &'static str,
    path: &Path,
    request: &Request,
    timeout: std::time::Duration,
) -> std::io::Result<Response> {
    let stream = ipc::connect(path)?;
    let wake_stream = stream.try_clone()?;
    let request = request.clone();
    let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::spawn(move || {
        let result = send(&stream, &request).and_then(|()| read_response(&stream, build));
        let _ = reply_tx.send(result);
    });
    match reply_rx.recv_timeout(timeout) {
        Ok(result) => {
            worker
                .join()
                .map_err(|_| std::io::Error::other("daemon request worker panicked"))?;
            result
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            ipc::wake(&wake_stream);
            let _ = worker.join();
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "daemon request timed out",
            ))
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            let _ = worker.join();
            Err(std::io::Error::other("daemon request worker stopped"))
        }
    }
}

pub fn send(mut stream: &Stream, request: &Request) -> std::io::Result<()> {
    let mut line = serde_json::to_string(request)?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()
}

pub fn read_response(stream: &Stream, build: &str) -> std::io::Result<Response> {
    let limit = max_reply_wire_bytes();
    let mut reader = BufReader::new(stream.take(limit.saturating_add(1) as u64));
    let mut bytes = Vec::with_capacity(8192);
    reader.read_until(b'\n', &mut bytes)?;
    if bytes.len() > limit {
        return Err(reply_too_large());
    }
    let line = String::from_utf8(bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    Ok(interpret(&line, build))
}

pub fn reply_too_large() -> std::io::Error {
    let limit = max_reply_wire_bytes();
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!(
            "daemon reply exceeds the {} MiB wire limit",
            limit / (1024 * 1024)
        ),
    )
}

/// What a daemon says when it cannot READ what we sent. Only the deserializer
/// produces it — every refusal about content ("no such session") is worded by a
/// handler — so this prefix means one thing and nothing else.
const CANNOT_READ: &str = "bad request: ";

/// One reply, with the two shapes of version skew turned into words a person
/// can act on. Everything else is passed through exactly as the daemon wrote it:
/// a malformed request that is NOT skew must still say what it was.
pub fn interpret(line: &str, build: &str) -> Response {
    if line.trim().is_empty() {
        return Response::error(EMPTY_REPLY_ERROR);
    }
    match serde_json::from_str::<Response>(line) {
        // We serialized that request from this binary's own `Request`, so a
        // daemon on this build CANNOT fail to read it. One that did is not.
        Ok(Response::Error(reason)) => match reason.strip_prefix(CANNOT_READ) {
            Some(detail) => Response::error(skew(
                build,
                &format!("it could not read the request: {detail}"),
            )),
            None => Response::Error(reason),
        },
        Ok(other) => other,
        // The mirror: a reply we cannot read, from a daemon newer than we are.
        Err(e) => Response::error(skew(build, &format!("its reply did not parse: {e}"))),
    }
}

/// Every daemon deployed before any handshake existed can never announce its own
/// version, so the client's reaction to the failure is the only diagnosis that
/// reaches those users. The cure comes before the diagnosis so it fits the TUI footer.
fn skew(build: &str, detail: &str) -> String {
    // One line, cure first. The TUI footer is one row of `cols` and crops the
    // tail: measured at 80 columns, a message that led with the diagnosis lost
    // `remuda stop` off the right edge — the only actionable half of it.
    format!(
        "the daemon is not this build — run `remuda stop`, then this again. \
         This command is {build}; the daemon: {detail}",
    )
}
