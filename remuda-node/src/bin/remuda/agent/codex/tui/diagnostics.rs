//! The server shares no terminal with the interactive client. Never persist
//! diagnostic text or let notification delivery backpressure the pipe.
use crate::agent::attention::Reporter;
use remuda_core::workspace::events::AttentionReason;
use std::{
    io::{self, Read},
    process::ChildStderr,
    sync::mpsc::{sync_channel, SyncSender},
    thread,
};

#[derive(Clone)]
pub(super) struct Auth(SyncSender<bool>);

impl Auth {
    pub(super) fn start(stderr: ChildStderr) -> io::Result<Self> {
        let (tx, rx) = sync_channel(16);
        let auth = Self(tx);
        let sink = auth.clone();
        thread::Builder::new()
            .name("codex-stderr".into())
            .spawn(move || {
                drain(stderr, || {
                    let _ = sink.0.try_send(true);
                });
            })?;
        if let Some(mut reporter) = Reporter::from_session() {
            thread::Builder::new()
                .name("codex-auth".into())
                .spawn(move || {
                    for expired in rx {
                        reporter.observe(AttentionReason::CodexSignIn, expired);
                    }
                })?;
        }
        Ok(auth)
    }
    pub(super) fn observe(&self, event: &serde_json::Value) {
        if event["method"] == "account/login/completed" && event["params"]["success"] == true {
            let _ = self.0.send(false);
        }
    }
}

fn drain(mut input: impl Read, mut expired: impl FnMut()) {
    let mut chunk = [0; 8192];
    let mut line = Vec::with_capacity(8192);
    loop {
        let n = match input.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        };
        for &byte in &chunk[..n] {
            if byte == b'\n' {
                classify(&line, &mut expired);
                line.clear();
            } else if line.len() < 8192 {
                line.push(byte);
            }
        }
    }
    classify(&line, &mut expired);
}

fn classify(line: &[u8], expired: &mut impl FnMut()) {
    let mut words = line.split(|c| !c.is_ascii_alphanumeric() && *c != b'_');
    if words.any(|w| w == b"401") && words.any(|w| w == b"token_expired") {
        expired();
    }
}

#[test]
fn expiry_requires_both_markers_in_one_record() {
    let mut count = 0;
    let mut bytes = vec![b' '; 8187];
    bytes.extend_from_slice(b"\n401 token_expired\n401 wrong\ntoken_expired\n1401 token_expired\n401 token_expired_extra\n401 token_expired");
    drain(bytes.as_slice(), || count += 1);
    assert_eq!(count, 2);
}

#[test]
fn only_confirmed_login_resolves_expiry() {
    let (tx, rx) = sync_channel(2);
    let auth = Auth(tx);
    for method in ["account/updated", "account/login/completed"] {
        auth.observe(&serde_json::json!({"method":method,"params":{"success":false}}));
    }
    assert!(rx.try_recv().is_err());
    auth.observe(
        &serde_json::json!({"method":"account/login/completed","params":{"success":true}}),
    );
    assert_eq!(rx.try_recv(), Ok(false));
}
