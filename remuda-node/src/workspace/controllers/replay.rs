//! Observe commands accepted by the real policy, before adapter effects.
use super::*;
use serde::Deserialize;
use std::cell::RefCell;

#[derive(Debug)]
struct Decision {
    source: std::sync::Arc<[u8]>,
    event: String,
    command: String,
    state: String,
}

thread_local! {
    static TRACE: RefCell<Option<Vec<Decision>>> = const { RefCell::new(None) };
}

pub(super) fn record(source: &std::sync::Arc<[u8]>, event: &str, command: &str, state: &str) {
    TRACE.with_borrow_mut(|trace| {
        if let Some(trace) = trace {
            trace.push(Decision {
                source: source.clone(),
                event: event.into(),
                command: command.into(),
                state: state.into(),
            });
        }
    });
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    version: u8,
    id: String,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(tag = "event", deny_unknown_fields)]
enum Step {
    #[serde(rename = "notification.open")]
    Open { compact: bool, expect: Expect },
    #[serde(rename = "thread.ready")]
    Ready { expect: Expect },
    #[serde(rename = "message.loaded")]
    Loaded { can_reply: bool, expect: Expect },
    #[serde(rename = "message.back")]
    Back { expect: Expect },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expect {
    command: String,
    state: String,
}

fn replay(source: &[u8], case: &Scenario) {
    assert_eq!(case.version, 1);
    assert!(!case.steps.is_empty() && !case.id.is_empty());
    let file = TestPolicyFile::new("replay");
    std::fs::write(&file.0, source).unwrap();
    let policy = Policy::new(Some(file.0.clone()));
    assert_eq!(policy.source().as_deref(), Some(source));
    let mut route = None;
    for (index, step) in case.steps.iter().enumerate() {
        let at = format!("{} step {}", case.id, index + 1);
        TRACE.set(Some(Vec::new()));
        let expected = match step {
            Step::Open { compact, expect } => {
                assert!(route.is_none(), "{at}: already open");
                route = Some(policy.notification(*compact, &policy));
                expect
            }
            Step::Ready { expect } => {
                route.as_ref().expect(&at).thread_ready();
                expect
            }
            Step::Loaded { can_reply, expect } => {
                route.as_ref().expect(&at).focus_draft(*can_reply);
                expect
            }
            Step::Back { expect } => {
                route.take().expect(&at).back_to_list();
                expect
            }
        };
        let decisions = TRACE.take().unwrap();
        let [actual] = decisions.as_slice() else {
            panic!("{at}: expected one decision, got {}", decisions.len());
        };
        assert!(
            actual.source.as_ref() == source,
            "{at}: unexpected fallback"
        );
        assert_eq!(
            actual.command, expected.command,
            "{at} {} actual vs expected",
            actual.event
        );
        assert_eq!(actual.state, expected.state, "{at} {}", actual.event);
    }
}

const CASE: &str = include_str!("scenarios/notification-back.json");

#[test]
fn replay_workspace_without_effects() {
    for command in ["wait", "focus_draft"] {
        let script = with_rules(&format!(
            r#"transitions.loading["message.loaded"] = move("reading", "{command}")"#
        ));
        let case = serde_json::from_str(&CASE.replace("wait", command)).unwrap();
        replay(script.as_bytes(), &case);
    }
    let flow = Flow::new(BUNDLED.as_bytes().to_vec());
    assert!(flow
        .step("notification.open", "compact", false, &["open_thread"])
        .is_some());
    assert!(flow
        .step("thread.ready", "ready", true, &["load_message"])
        .is_some());
    assert!(flow
        .step("message.loaded", "can_reply", true, &["wait"])
        .is_some());
    assert!(flow
        .step("message.back", "back", true, &["restore_origin"])
        .is_some());
    assert!(flow
        .step(
            "message.loaded",
            "can_reply",
            true,
            &["wait", "focus_draft"]
        )
        .is_none());
}

#[test]
#[should_panic(expected = "notification-back step 3 message.loaded actual vs expected")]
fn wrong_expectation_does_not_change_the_decision() {
    replay(
        BUNDLED.as_bytes(),
        &serde_json::from_str(&CASE.replace("wait", "focus_draft")).unwrap(),
    );
}

#[test]
fn disk_and_embedded_workspaces_match() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/workspace/controllers");
    assert_eq!(bundle::external(&dir), BUNDLED);
    replay(BUNDLED.as_bytes(), &serde_json::from_str(CASE).unwrap());
}

#[test]
#[ignore = "tools/replay supplies the external source directory and scenario"]
fn external_workspace() {
    use sha2::{Digest, Sha256};
    let dir = PathBuf::from(std::env::var_os("REMUDA_REPLAY_DIR").unwrap());
    let path = PathBuf::from(std::env::var_os("REMUDA_REPLAY_CASE").unwrap());
    let case: Scenario = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let source = bundle::external(&dir);
    println!("external {:x} {}", Sha256::digest(&source), case.id);
    replay(source.as_bytes(), &case);
    println!("REPLAY_OK {}", case.steps.len());
}
