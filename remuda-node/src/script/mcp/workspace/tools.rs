use super::{
    arguments,
    operations::*,
    profile::{Access, Profile},
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::path::Path;

pub(super) const NAMES: &[&str] = &[
    "workspace_nodes",
    "workspace_sessions",
    "workspace_terminal_read",
    "workspace_conversation_read",
    "workspace_drive_list",
    "workspace_drive_read",
    "workspace_terminal_send",
    "workspace_conversation_send",
    "workspace_drive_write",
    "workspace_session_start",
];

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

fn enabled(profile: &Profile, name: &str) -> bool {
    if profile.publication.denies(name) {
        return false;
    }
    let write = profile.access == Access::Write;
    match name {
        "workspace_nodes"
        | "workspace_sessions"
        | "workspace_terminal_read"
        | "workspace_conversation_read" => true,
        "workspace_drive_list" | "workspace_drive_read" => profile.drive_root.is_some(),
        "workspace_terminal_send" | "workspace_conversation_send" => write,
        "workspace_drive_write" => write && profile.drive_root.is_some(),
        "workspace_session_start" => write && !profile.launch.is_empty(),
        _ => false,
    }
}

pub(super) fn dispatch(socket: &Path, profile: &Profile, params: &Value) -> Result<Value, String> {
    let name = params["name"].as_str().ok_or("missing tool name")?;
    if !enabled(profile, name) {
        return Err("tool is outside this workspace profile".into());
    }
    let workspace = Workspace { socket, profile };
    let args = arguments(params);
    match name {
        "workspace_nodes" => {
            decode::<Empty>(args)?;
            workspace.nodes()
        }
        "workspace_sessions" => workspace.sessions(decode(args)?),
        "workspace_terminal_read" => workspace.terminal(decode(args)?),
        "workspace_conversation_read" => workspace.conversation(decode(args)?),
        "workspace_drive_list" => workspace.list_drive(decode(args)?),
        "workspace_drive_read" => workspace.read_drive(decode(args)?),
        "workspace_terminal_send" => workspace.send(decode(args)?),
        "workspace_conversation_send" => workspace.message(decode(args)?),
        "workspace_drive_write" => workspace.write_drive(decode(args)?),
        "workspace_session_start" => workspace.start(decode(args)?),
        _ => Err("unknown workspace tool".into()),
    }
}

fn decode<T: DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|error| format!("invalid workspace arguments: {error}"))
}

pub(super) fn descriptors(profile: &Profile) -> Vec<Value> {
    NAMES
        .iter()
        .filter(|name| enabled(profile, name))
        .map(|name| descriptor(name, profile))
        .collect()
}

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
}

fn descriptor(name: &str, profile: &Profile) -> Value {
    let string = json!({"type": "string"});
    let node = json!({"type": "string", "description": "Exact listed peer fingerprint; omit for the local node."});
    let target = schema(
        json!({"node": node, "session": string, "instance_id": string}),
        &["session", "instance_id"],
    );
    let id = json!({"type": "string", "pattern": "^[0-9a-f]{32}$",
        "description": "Unique request ID. Reuse the same ID and all arguments if retrying."});
    let (description, input, read, idempotent) = match name {
        "workspace_nodes" => ("List the local node and approved admitted peers.",
            schema(json!({}), &[]), true, true),
        "workspace_sessions" => ("List sessions and their exact instance IDs on an approved node.",
            schema(json!({"node": node}), &[]), true, true),
        "workspace_terminal_read" => ("Read a bounded plain-text snapshot of the exact terminal instance.",
            target, true, true),
        "workspace_conversation_read" => ("Read one page of the Browser conversation. Retain the returned mailbox when replying.",
            schema(json!({"target": target, "mailbox": string, "thread_id": string,
                "before_seq": {"type": "integer", "minimum": 1}}), &["target"]), true, true),
        "workspace_drive_list" => ("List one page of the approved Drive directory.",
            schema(json!({"directory": string, "after": string}), &[]), true, true),
        "workspace_drive_read" => ("Read an approved remuda:/// UTF-8 document up to 32 KiB.",
            schema(json!({"uri": string}), &["uri"]), true, true),
        "workspace_terminal_send" => ("Send one nonempty line with Return to the exact terminal instance. An input ACK does not confirm submission or task acceptance. Check the screen, task receipt and any pending approval. Do not automatically resend or send extra Return.",
            schema(json!({"target": target, "text": string, "request_id": id}), &["target", "text", "request_id"]), false, true),
        "workspace_conversation_send" => ("Send a message or reply in the exact Browser mailbox. Use a reply_to message ID for an existing thread.",
            schema(json!({"target": target, "mailbox": string, "text": string, "subject": string,
                "reply_to": string, "request_id": id}), &["target", "mailbox", "text", "request_id"]), false, true),
        "workspace_drive_write" => ("Create a UTF-8 file up to 32 KiB in the approved Drive without overwriting.",
            schema(json!({"uri": string, "text": string}), &["uri", "text"]), false, false),
        "workspace_session_start" => ("Start a local session with an operator-configured launch. Inspect the session list after an uncertain response.",
            schema(json!({"name": string, "launch": {"type": "string",
                "enum": profile.launch.keys().collect::<Vec<_>>()}}), &["name", "launch"]), false, false),
        _ => unreachable!("descriptor for an undeclared workspace operation"),
    };
    let terminal = name == "workspace_terminal_send";
    let irreversible = terminal || name == "workspace_conversation_send";
    let control = profile
        .publication
        .requires_control(irreversible || name == "workspace_session_start");
    json!({"name": name, "description": description, "inputSchema": input,
        "_meta": {"remuda/controlRequired": control},
        "annotations": {"readOnlyHint": read, "idempotentHint": idempotent,
            "destructiveHint": irreversible, "openWorldHint": terminal}})
}
