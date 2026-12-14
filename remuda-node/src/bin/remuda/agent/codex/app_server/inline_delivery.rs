//! Deliver Butler inbox text to a pinned Codex thread and verify its presentation.

use super::{
    emit_fields, emit_status, platform_supported, request_binding, token, validate_request_identity,
};
use super::{Manifest, Pin, Request};
use remuda_core::workspace::inbox::INLINE_BODY_BYTES;
use serde::Deserialize;
use serde_json::json;
use std::path::Path;
use std::process::ExitCode;

const LEGACY_PREVIEW_BYTES: usize = 512;
const FOOTER_PREFIX: &str = "\n\nmessage from ";
const MAX_SENDER_BYTES: usize = 64;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum InlineOutcome {
    Presented,
    Queued,
    NotWritten(&'static str),
    Uncertain(&'static str),
}

impl InlineOutcome {
    fn emit(self) -> ExitCode {
        match self {
            Self::Presented => emit_fields(json!({"outcome": "presented"})),
            Self::Queued => emit_fields(json!({"outcome": "queued"})),
            Self::NotWritten(reason) => emit_status("definitely_not_written", reason),
            Self::Uncertain(reason) => emit_status("uncertain", reason),
        }
    }
}

pub(crate) fn run(args: &[&str]) -> ExitCode {
    if args == ["--help"] || args == ["-h"] {
        println!("remuda _codex_inline\nRead one Butler inbox delivery from stdin and return a typed presentation outcome.");
        return ExitCode::SUCCESS;
    }
    if args == ["--probe"] {
        return run_probe();
    }
    if !args.is_empty() {
        return InlineOutcome::NotWritten("invalid_args").emit();
    }
    if !platform_supported() {
        return InlineOutcome::NotWritten("unsupported_platform").emit();
    }
    run_request()
        .unwrap_or_else(InlineOutcome::NotWritten)
        .emit()
}

fn run_request() -> Result<InlineOutcome, &'static str> {
    let text = crate::agent::notice::read_stdin()?;
    let request: Request = serde_json::from_str(&text).map_err(|_| "invalid_request")?;
    validate_inline_request(&request)?;
    let (manifest, pin) = request_binding(
        Path::new(&request.binding),
        &request.nonce,
        &request.session,
    )?;
    Ok(deliver(&request, &manifest, &pin))
}

// The async process seam has no stdin. This JSON contains only the existing
// binding identity and a correlation ID, with no message or endpoint data.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProbeRequest {
    id: String,
    binding: String,
    nonce: String,
    session: String,
}

fn run_probe() -> ExitCode {
    let Ok(raw) = std::env::var("REMUDA_CODEX_INLINE_PROBE") else {
        return emit_status("unavailable", "invalid_request");
    };
    let Ok(request) = serde_json::from_str::<ProbeRequest>(&raw) else {
        return emit_status("unavailable", "invalid_request");
    };
    let result = probe_binding(&request);
    match result {
        Ok(()) => emit_fields(json!({"id": request.id, "outcome": "available"})),
        Err(reason) => emit_fields(json!({
            "id": request.id, "outcome": "unavailable", "reason": reason
        })),
    }
}

fn probe_binding(request: &ProbeRequest) -> Result<(), &'static str> {
    if !platform_supported() {
        return Err("unsupported_platform");
    }
    let path = Path::new(&request.binding);
    if !token(&request.id)
        || !token(&request.nonce)
        || !token(&request.session)
        || !path.is_absolute()
    {
        return Err("invalid_request");
    }
    let (manifest, pin) = request_binding(path, &request.nonce, &request.session)?;
    #[cfg(unix)]
    return transport::probe(&manifest, &pin);
    #[cfg(not(unix))]
    {
        let _ = (manifest, pin);
        Err("unsupported_platform")
    }
}

fn validate_inline_request(request: &Request) -> Result<(), &'static str> {
    validate_request_identity(request)?;
    let [message_id] = request.message_ids.as_slice() else {
        return Err("invalid_request");
    };
    let (body, footer) = request
        .text
        .rsplit_once(FOOTER_PREFIX)
        .ok_or("invalid_request")?;
    let (sender_and_time, reply_id) = footer
        .rsplit_once(" · reply to ")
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

#[cfg(all(test, unix))]
pub(super) use transport::probe as probe_inline;

#[cfg(unix)]
mod transport {
    use super::{InlineOutcome, Manifest, Pin, Request};
    use crate::agent::codex::app_server::{
        add_outcome, add_request, connect_pinned, exchange, fingerprint_still, preflight_minimum,
        result_for, LiveIdentity, Outcome,
    };
    use serde_json::{json, Value};
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::time::{Duration, Instant};

    const MIN_CODEX_INLINE: [u64; 3] = [0, 171, 0];
    const PRESENTATION_TIMEOUT: Duration = Duration::from_millis(2500);
    const POLL_DELAY: Duration = Duration::from_millis(100);
    const RECENT_ITEM_LIMIT: usize = 16;

    fn ready(
        manifest: &Manifest,
        pin: &Pin,
    ) -> Result<(UnixStream, LiveIdentity, u64, bool), &'static str> {
        let socket = Path::new(&manifest.socket);
        let (mut stream, live) = connect_pinned(manifest, pin)?;
        let (id, idle) = preflight_minimum(&mut stream, &manifest.thread, MIN_CODEX_INLINE)
            .map_err(|reason| match reason {
                "transport" | "transport_closed" => "preflight_transport",
                _ => reason,
            })?;
        if !fingerprint_still(socket, live) {
            return Err("endpoint_unverified");
        }
        Ok((stream, live, id, idle))
    }

    pub(in super::super) fn probe(manifest: &Manifest, pin: &Pin) -> Result<(), &'static str> {
        ready(manifest, pin).map(|_| ())
    }

    pub(super) fn deliver(request: &Request, manifest: &Manifest, pin: &Pin) -> InlineOutcome {
        let (mut stream, live, id, idle) = match ready(manifest, pin) {
            Ok(ready) => ready,
            Err(reason) => return InlineOutcome::NotWritten(reason),
        };
        let thread = &manifest.thread;
        let socket = Path::new(&manifest.socket);
        let add = add_request(request, thread, id);
        match exchange(&mut stream, &add, id) {
            Ok(reply) => match add_outcome(&reply, id, &request.request_id, &request.text) {
                Outcome::Accepted => {}
                Outcome::NotWritten(reason) => return InlineOutcome::NotWritten(reason),
                Outcome::Uncertain(reason) => return InlineOutcome::Uncertain(reason),
            },
            Err(reason) => return InlineOutcome::Uncertain(reason),
        }
        if !idle {
            return queued(socket, live);
        }

        // An acknowledged queue entry can outlive the presentation probe.
        // Poll by client ID only, without offering the same input again.
        match wait_for_presentation(&mut stream, thread, id + 1, request) {
            Ok(()) if fingerprint_still(socket, live) => InlineOutcome::Presented,
            Ok(()) => InlineOutcome::Uncertain("endpoint_unverified"),
            Err("presentation_timeout") => queued(socket, live),
            Err(reason) => InlineOutcome::Uncertain(reason),
        }
    }

    fn queued(socket: &Path, live: LiveIdentity) -> InlineOutcome {
        if fingerprint_still(socket, live) {
            InlineOutcome::Queued
        } else {
            InlineOutcome::Uncertain("endpoint_unverified")
        }
    }

    fn wait_for_presentation(
        stream: &mut UnixStream,
        thread: &str,
        mut id: u64,
        request: &Request,
    ) -> Result<(), &'static str> {
        let deadline = Instant::now() + PRESENTATION_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("presentation_timeout");
            }
            stream
                .set_read_timeout(Some(remaining))
                .map_err(|_| "transport")?;
            stream
                .set_write_timeout(Some(remaining))
                .map_err(|_| "transport")?;
            let list = json!({
                "id": id,
                "method": "thread/items/list",
                "params": {"threadId": thread, "limit": RECENT_ITEM_LIMIT, "sortDirection": "desc"}
            });
            let reply = exchange(stream, &list, id)?;
            if let Some(result) = result_for(&reply, id) {
                let items = result
                    .get("data")
                    .and_then(Value::as_array)
                    .ok_or("presentation_unavailable")?;
                if presentation_matches(items, request)? {
                    return Ok(());
                }
            } else if !transcript_unpublished(&reply) {
                return Err("presentation_unavailable");
            }
            // A first turn may not have published a transcript yet. Recheck
            // only this read within the same deadline, never replaying input.
            id += 1;
            std::thread::sleep(POLL_DELAY.min(deadline.saturating_duration_since(Instant::now())));
        }
    }

    fn transcript_unpublished(reply: &Value) -> bool {
        // 0.171.0 sends this method-not-found reply until its first rollout is readable.
        reply.pointer("/error/code").and_then(Value::as_i64) == Some(-32601)
            && reply.pointer("/error/message").and_then(Value::as_str)
                == Some("thread/items/list is not supported yet")
    }

    fn presentation_matches(items: &[Value], request: &Request) -> Result<bool, &'static str> {
        let mut matches = items.iter().filter(|entry| {
            entry.pointer("/item/clientId").and_then(Value::as_str) == Some(&request.request_id)
        });
        let Some(entry) = matches.next() else {
            return Ok(false);
        };
        let expected = json!([{"type":"text", "text":request.text, "text_elements":[]}]);
        if matches.next().is_some()
            || entry.pointer("/item/type").and_then(Value::as_str) != Some("userMessage")
            || entry.pointer("/item/content") != Some(&expected)
            || !nonempty(entry.get("turnId"))
            || !nonempty(entry.pointer("/item/id"))
        {
            return Err("presentation_mismatch");
        }
        Ok(entry.get("completedAtMs").and_then(Value::as_u64).is_some())
    }

    fn nonempty(value: Option<&Value>) -> bool {
        value
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty())
    }
}

#[cfg(unix)]
pub(super) fn deliver(request: &Request, manifest: &Manifest, pin: &Pin) -> InlineOutcome {
    transport::deliver(request, manifest, pin)
}

#[cfg(not(unix))]
fn deliver(_request: &Request, _manifest: &Manifest, _pin: &Pin) -> InlineOutcome {
    InlineOutcome::NotWritten("unsupported_platform")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(body_and_footer: String) -> Request {
        Request {
            version: 1,
            binding: std::env::temp_dir()
                .join("private-codex/manifest.json")
                .to_string_lossy()
                .into_owned(),
            nonce: "frozen-nonce".into(),
            session: "member".into(),
            instance: "active-instance".into(),
            request_id: "msg_exact".into(),
            text: body_and_footer,
            message_ids: vec!["01ABC".into()],
        }
    }

    #[test]
    fn inline_uses_the_exact_footer_and_leaves_notice_grammar_unchanged() {
        let footer = "\n\nmessage from user at 2026-12-04T15:21:00Z · reply to 01ABC";
        assert!(validate_inline_request(&request(format!("설계 문서 만들어줘{footer}"))).is_ok());
        assert!(validate_inline_request(&request(format!("bad\x1b{footer}"))).is_err());
        assert!(validate_inline_request(&request(format!("wrong{footer}-suffix"))).is_err());
        let notice = super::super::validate_request;
        assert!(notice(&request(format!("설계 문서 만들어줘{footer}"))).is_err());
        assert!(notice(&request(crate::agent::notice::canonical_notice(&[
            "01ABC".into()
        ])))
        .is_ok());
    }

    #[test]
    fn inline_preserves_named_senders_without_accepting_controls_or_forged_reply_ids() {
        let prompt = |sender: &str, id: &str| {
            request(format!("Check the release\n\nmessage from {sender} at 2026-12-04T15:21:00Z · reply to {id}"))
        };
        for sender in [
            "Butler schedule",
            "build at office",
            "리뷰 세션",
            "forwarded by operator",
        ] {
            assert!(validate_inline_request(&prompt(sender, "01ABC")).is_ok());
        }
        for sender in ["", " 	", "member\nother", "bad\x1bname", &"a".repeat(65)] {
            assert!(validate_inline_request(&prompt(sender, "01ABC")).is_err());
        }
        assert!(validate_inline_request(&prompt("Butler schedule", "wrong-id")).is_err());
    }

    #[test]
    fn inline_validates_the_utf8_preview_bound_and_preserves_the_same_mail_id() {
        let footer = "\n\nmessage from user at 2026-12-04T15:21:00Z · reply to 01ABC";
        let short = "한".repeat(682); // 2046 bytes; the next code point crosses the limit.
        let exact = format!("{short}ab");
        assert!(validate_inline_request(&request(format!("{exact}{footer}"))).is_ok());
        let long = format!("{short}한");
        assert!(validate_inline_request(&request(format!("{long}{footer}"))).is_err());
        let preview = format!("{short}…{footer}\nFull message: remuda butler inbox 01ABC");
        assert!(validate_inline_request(&request(preview.clone())).is_ok());
        let legacy = format!(
            "{}…{footer}\nFull message: remuda butler inbox 01ABC",
            "한".repeat(170)
        );
        assert!(validate_inline_request(&request(legacy)).is_ok());
        assert!(
            validate_inline_request(&request(preview.replace("inbox 01ABC", "inbox 02ABC")))
                .is_err()
        );
    }
}
