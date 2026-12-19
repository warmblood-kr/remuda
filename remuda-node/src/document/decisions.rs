//! Explicit annotations in existing authorized Inbox messages.

use crate::terminal::links::Target;
use remuda_client_core::inbox::Message;

pub const DECISION: &str = "Remuda-Decision: ";
const NEXT_ACTION: &str = "Remuda-Next-Action";

/// The user's designated evidence. Ordinary links remain independently readable.
pub fn evidence(message: &Message) -> Option<&str> {
    let uri = first_line(message)?.strip_prefix(DECISION)?;
    match Target::parse(uri)? {
        Target::Drive(link) if link.evidence.is_some() => Some(uri),
        _ => None,
    }
}

/// Present the human text beneath an explicit review annotation.
pub fn body(message: &Message) -> &str {
    if evidence(message).is_some() || first_line(message) == Some(NEXT_ACTION) {
        return message
            .text
            .split_once('\n')
            .map_or("", |(_, body)| body.trim_start());
    }
    &message.text
}

pub fn links(message: &Message) -> Vec<String> {
    evidence(message).map_or_else(
        || super::links::in_message(&message.text),
        |uri| vec![uri.to_owned()],
    )
}

/// Only the caller's visible Inbox projection participates in this lookup.
pub fn next_actions<'a>(
    decision: &'a Message,
    visible: &'a [Message],
) -> impl Iterator<Item = (usize, &'a Message)> {
    let is_decision = evidence(decision).is_some();
    visible.iter().enumerate().filter(move |(_, action)| {
        is_decision
            && action.same_thread(decision)
            && action.in_reply_to_id() == Some(&decision.message_id)
            && first_line(action) == Some(NEXT_ACTION)
    })
}

fn first_line(message: &Message) -> Option<&str> {
    if message.forward_of.is_some() || message.receipt_of.is_some() {
        return None;
    }
    message.text.lines().next()
}

#[cfg(test)]
#[test]
fn only_visible_direct_annotated_replies_are_actions() {
    use serde_json::json;

    let message = |id, parent, root, body: String, forward| {
        serde_json::from_value::<Message>(json!({
            "message_id": id, "thread_id": root, "in_reply_to": parent,
            "from":{"alias":"Reviewer"}, "text":body, "subject":"",
            "created_at":"", "is_read":false, "forward_of": forward,
        }))
        .unwrap()
    };
    let decision_text = format!(
        "{DECISION}remuda:///report.md?sha256={}#findings\r\n\r\nAccepted v3.",
        "b".repeat(64)
    );
    let action_text = format!("{NEXT_ACTION}\r\n\r\nPublish v3.");
    let decision = message(
        "decision",
        "v3",
        "thread",
        decision_text.clone(),
        None::<&str>,
    );
    let cited = evidence(&decision).unwrap();
    assert!(cited.ends_with("#findings"));
    assert_eq!(links(&decision), [cited]);
    assert_eq!(body(&decision), "Accepted v3.");
    let forwarded = message(
        "forward",
        "v3",
        "thread",
        decision_text.clone(),
        Some("decision"),
    );
    let quoted = message("quote", "v3", "thread", format!("> {decision_text}"), None);
    assert!(evidence(&forwarded).is_none());
    assert!(evidence(&quoted).is_none());
    let actions = [
        message("next", "decision", "thread", action_text.clone(), None),
        message(
            "late",
            "decision",
            "thread",
            "Open the PR in spare time".into(),
            None,
        ),
        message("descendant", "next", "thread", action_text.clone(), None),
        message("other", "decision", "different", action_text.clone(), None),
        message("forward", "decision", "thread", action_text, Some("next")),
    ];
    let ids: Vec<_> = next_actions(&decision, &actions)
        .map(|(_, message)| message.message_id.as_str())
        .collect();
    assert_eq!(ids, ["next"]);
    assert_eq!(body(&actions[0]), "Publish v3.");
    assert!(next_actions(&decision, &actions[1..]).next().is_none());
}
