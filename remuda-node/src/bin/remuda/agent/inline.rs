//! Shared body and read-only probe contracts for native inbox input.

use super::notice::is_token;
use remuda_core::workspace::inbox::INLINE_BODY_BYTES;
use serde::Deserialize;
use serde_json::json;
use std::{path::Path, process::ExitCode};

const LEGACY_PREVIEW_BYTES: usize = 512;
const FOOTER_PREFIX: &str = "\n\nmessage from ";
const MAX_SENDER_BYTES: usize = 64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProbeRequest {
    id: String,
    pub(super) binding: String,
    pub(super) nonce: String,
    pub(super) session: String,
}

// The async process seam has no stdin. The request has a local binding
// identity and a correlation ID, with no message body or endpoint.
pub(super) fn probe(check: impl FnOnce(&ProbeRequest) -> Result<(), &'static str>) -> ExitCode {
    let request = std::env::var("REMUDA_INLINE_PROBE")
        .ok()
        .filter(|raw| raw.len() <= 8192)
        .and_then(|raw| serde_json::from_str::<ProbeRequest>(&raw).ok());
    let Some(request) = request.filter(|request| {
        is_token(&request.id)
            && is_token(&request.nonce)
            && is_token(&request.session)
            && Path::new(&request.binding).is_absolute()
    }) else {
        return ExitCode::FAILURE;
    };
    let response = match check(&request) {
        Ok(()) => json!({"id": request.id, "outcome": "available"}),
        Err(reason) => json!({"id": request.id, "outcome": "unavailable", "reason": reason}),
    };
    println!("{response}");
    ExitCode::SUCCESS
}

pub(super) fn validate_text(text: &str, message_ids: &[String]) -> Result<(), &'static str> {
    let [message_id] = message_ids else {
        return Err("invalid_request");
    };
    let (body, footer) = text.rsplit_once(FOOTER_PREFIX).ok_or("invalid_request")?;
    let (sender_and_time, reply_id) = footer
        .rsplit_once(" · reply via remuda butler reply ")
        .or_else(|| footer.rsplit_once(" · reply to "))
        .ok_or("invalid_request")?;
    let (sender, timestamp) = sender_and_time
        .rsplit_once(" at ")
        .ok_or("invalid_request")?;
    if sender.trim().is_empty()
        || sender.len() > MAX_SENDER_BYTES
        || sender.chars().any(char::is_control)
        || !timestamp_is_canonical(timestamp)
        || body.is_empty()
        || body.chars().any(disallowed_control)
    {
        return Err("invalid_request");
    }
    if reply_id == message_id && body.len() <= INLINE_BODY_BYTES {
        return Ok(());
    }
    let preview_footer = format!("{message_id}\nFull message: remuda butler inbox {message_id}");
    let preview_body = body.strip_suffix('…').map(str::len);
    if reply_id == preview_footer
        && preview_body.is_some_and(|length| {
            [INLINE_BODY_BYTES, LEGACY_PREVIEW_BYTES]
                .iter()
                .any(|&limit| (limit - 3..=limit).contains(&length))
        })
    {
        return Ok(());
    }
    Err("invalid_request")
}

fn timestamp_is_canonical(timestamp: &str) -> bool {
    timestamp.len() == 20
        && timestamp
            .bytes()
            .zip(b"0000-00-00T00:00:00Z")
            .all(|(actual, expected)| {
                if *expected == b'0' {
                    actual.is_ascii_digit()
                } else {
                    actual == *expected
                }
            })
}

fn disallowed_control(ch: char) -> bool {
    ch.is_control() && !matches!(ch, '\t' | '\r' | '\n')
}
