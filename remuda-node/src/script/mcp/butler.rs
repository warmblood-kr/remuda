//! Allowlisted MCP surface for an operator's private ChatGPT connection.

use super::{handle_protocol, ok_reply, tool_error, tool_text};
use crate::connection::local;
use remuda_core::{
    protocol::{Request, Response},
    workspace::inbox::{InboxOp, InboxRoutes},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_FRAME: u64 = 128 * 1024;
const TIMEOUT: Duration = Duration::from_secs(8);
const BUTLER: &str = "butler";
const SUBJECT: &str = "ChatGPT task";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submission {
    request_id: String,
    butler_instance: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThreadQuery {
    thread_id: String,
    before_seq: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FollowUp {
    thread_id: String,
    request_id: String,
    butler_instance: String,
    text: String,
}

pub fn serve(socket: &Path) -> io::Result<()> {
    let connector = Connector::new(socket);
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    loop {
        let mut line = String::new();
        let count = input.by_ref().take(MAX_FRAME + 1).read_line(&mut line)?;
        if count == 0 {
            return Ok(());
        }
        if count as u64 > MAX_FRAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "MCP frame too large",
            ));
        }
        if let Some(reply) = connector.handle(&line) {
            writeln!(output, "{reply}")?;
            output.flush()?;
        }
    }
}

pub struct Connector {
    socket: PathBuf,
}

impl Connector {
    pub fn new(socket: &Path) -> Self {
        Self {
            socket: socket.to_owned(),
        }
    }

    fn handle(&self, line: &str) -> Option<String> {
        handle_protocol(
            line,
            "remuda-butler",
            || Ok(tools()),
            |id, params| {
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let result = self.call(params["name"].as_str(), args);
                ok_reply(
                    id,
                    match result {
                        Ok(value) => {
                            let mut result = tool_text(&value.to_string());
                            result["structuredContent"] = value;
                            result
                        }
                        Err(error) => tool_error(&error),
                    },
                )
            },
        )
    }

    fn call(&self, name: Option<&str>, args: Value) -> Result<Value, String> {
        match name {
            Some("butler_workspace_status")
                if args.as_object().is_some_and(|map| map.is_empty()) =>
            {
                self.status()
            }
            Some("butler_workspace_status") => Err("Butler status takes no arguments".into()),
            Some("butler_submit_task") => self.submit(decode(args)?),
            Some("butler_task_thread") => self.thread(decode(args)?),
            Some("butler_follow_up") => self.follow_up(decode(args)?),
            _ => Err("tool is outside the Butler tunnel profile".into()),
        }
    }

    pub fn status(&self) -> Result<Value, String> {
        let response = local::request_with_timeout(&self.socket, &Request::List, TIMEOUT)
            .map_err(|_| "the local Remuda daemon is unavailable")?;
        let Response::Sessions(rows) = response else {
            return Err("the local Remuda session list is unavailable".into());
        };
        let butler = rows.iter().find(|row| row.name == BUTLER);
        let instance = butler
            .filter(|row| row.alive && !row.unavailable)
            .and_then(|row| row.instance_id.as_deref());
        let mailbox = self.local_home().is_ok()
            && self
                .mail(InboxOp::Archive {
                    after_seq: Some(i64::MAX as u64),
                    member_id: None,
                    thread_id: None,
                })
                .is_ok();
        Ok(json!({
            "butler": if instance.is_some() { "available" } else { "unavailable" },
            "butler_instance": instance,
            "operator_inbox": if mailbox { "ready" } else { "unavailable" },
            "local_live_sessions": rows.iter().filter(|row| row.alive && !row.unavailable).count(),
        }))
    }

    fn local_home(&self) -> Result<String, String> {
        let value = self.request(Request::LocalOperatorInboxRoutes)?;
        let routes: InboxRoutes = decode(value)?;
        routes
            .local_home
            .ok_or_else(|| "connect the local Remuda node to its cluster first".into())
    }

    fn submit(&self, draft: Submission) -> Result<Value, String> {
        validate_submission(&draft)?;
        let op = InboxOp::Send {
            session: BUTLER.into(),
            instance_id: draft.butler_instance,
            node: None,
            subject: Some(SUBJECT.into()),
            text: draft.text,
        };
        self.write(op, &draft.request_id)
    }

    fn thread(&self, query: ThreadQuery) -> Result<Value, String> {
        self.require_task_root(&query.thread_id)?;
        let history = self.mail(InboxOp::History {
            session: None,
            instance_id: None,
            node: None,
            thread_id: Some(query.thread_id),
            // An explicit backwards cursor reads history without marking it read.
            before_seq: Some(query.before_seq.unwrap_or(i64::MAX as u64)),
            after_seq: None,
        })?;
        let messages = history["messages"]
            .as_array()
            .ok_or("Butler returned invalid thread history")?;
        let messages: Vec<_> = messages
            .iter()
            .filter(|message| message["receipt_of"].is_null())
            .map(|message| {
                json!({
                    "message_id": message["message_id"],
                    "author": message["from"]["session"],
                    "created_at": message["created_at"],
                    "text": message["text"],
                })
            })
            .collect();
        Ok(json!({"messages": messages, "previous_before_seq": history["previous_before_seq"]}))
    }

    fn follow_up(&self, follow_up: FollowUp) -> Result<Value, String> {
        let draft = Submission {
            request_id: follow_up.request_id,
            butler_instance: follow_up.butler_instance,
            text: follow_up.text,
        };
        validate_submission(&draft)?;
        self.require_task_root(&follow_up.thread_id)?;
        let op = InboxOp::Reply {
            session: BUTLER.into(),
            instance_id: draft.butler_instance,
            node: None,
            message_id: follow_up.thread_id,
            text: draft.text,
        };
        self.write(op, &draft.request_id)
    }

    fn require_task_root(&self, thread_id: &str) -> Result<(), String> {
        if thread_id.len() != 26
            || !thread_id
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        {
            return Err("provide the Butler task's original message ID".into());
        }
        let archive = self.mail(InboxOp::Archive {
            after_seq: None,
            member_id: None,
            thread_id: Some(thread_id.into()),
        })?;
        let message = &archive["messages"][0];
        if message["message_id"].as_str() == Some(thread_id)
            && message["subject"].as_str() == Some(SUBJECT)
            && message["from"]["kind"].as_str() == Some("operator")
            && message["from"]["host"].as_str() == Some("local")
            && message["to"]["session"].as_str() == Some(BUTLER)
        {
            Ok(())
        } else {
            Err("this thread is outside the ChatGPT Butler task scope".into())
        }
    }

    fn write(&self, operation: InboxOp, request_id: &str) -> Result<Value, String> {
        let response = self.request(Request::LocalOperatorInboxAt {
            destination: self.local_home()?,
            operation,
            request_id: Some(format!("chatgpt_{request_id}")),
        })?;
        let id = response["message_id"]
            .as_str()
            .ok_or("Butler did not return a message ID")?;
        Ok(json!({"status":"accepted", "message_id":id, "request_id":request_id}))
    }

    fn mail(&self, op: InboxOp) -> Result<Value, String> {
        self.request(Request::LocalOperatorInbox(op))
    }

    fn request(&self, request: Request) -> Result<Value, String> {
        match local::request_with_timeout(&self.socket, &request, TIMEOUT) {
            Ok(Response::Value(raw)) => serde_json::from_str(&raw)
                .map_err(|_| "Butler returned an invalid inbox response".into()),
            Ok(Response::Error(error)) if error.contains("different content") =>
                Err("this request ID is already associated with different content".into()),
            Ok(Response::Error(error)) if error.contains("not the current registered Butler instance") =>
                Err("that Butler instance is no longer current; fetch status before starting a new request".into()),
            Ok(Response::Error(_)) => Err("the local Butler operator inbox did not accept the operation".into()),
            Err(_) => Err("the local daemon did not confirm the operation; reuse the same request ID and arguments if retrying".into()),
            _ => Err("the local Butler operator inbox is unavailable".into()),
        }
    }
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|_| "invalid Butler tool arguments".into())
}

fn validate_submission(draft: &Submission) -> Result<(), String> {
    if draft.request_id.is_empty()
        || draft.request_id.len() > 96
        || !draft
            .request_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(
            "request ID must be 1–96 ASCII letters, digits, underscores, or hyphens".into(),
        );
    }
    if draft.butler_instance.is_empty()
        || draft.butler_instance.len() > 256
        || draft.butler_instance.chars().any(char::is_control)
        || draft.text.trim().is_empty()
        || draft.text.len() > 64 * 1024
    {
        return Err(
            "provide the current Butler instance and a nonempty message up to 64 KiB".into(),
        );
    }
    Ok(())
}

fn tools() -> Vec<Value> {
    let request_id =
        json!({"type":"string","description":"Generate once per request. Reuse it on retries."});
    let instance = json!({"type":"string","description":"Copy from workspace status. Keep it unchanged on retries."});
    let text =
        json!({"type":"string","description":"Task, context, or follow-up in the user's words."});
    let thread_id = json!({"type":"string","description":"The original message_id returned when the task was accepted."});
    vec![
        descriptor("butler_workspace_status",
            "Get Butler and inbox availability on this node. Use butler_instance when submitting a task.",
            json!({}), &[], true),
        descriptor("butler_submit_task",
            "Hand a request to the local Butler inbox. Accepted means stored, not started. Reuse every argument when retrying.",
            json!({"request_id": request_id, "butler_instance": instance, "text": text}),
            &["request_id", "butler_instance", "text"], false),
        descriptor("butler_task_thread",
            "Read a ChatGPT Butler task and its replies. Use previous_before_seq for an older page.",
            json!({"thread_id": thread_id, "before_seq":{"type":"integer","minimum":1}}),
            &["thread_id"], true),
        descriptor("butler_follow_up",
            "Add a message to a ChatGPT Butler task thread. Reuse every argument when retrying.",
            json!({"thread_id": thread_id, "request_id": request_id, "butler_instance": instance, "text": text}),
            &["thread_id", "request_id", "butler_instance", "text"], false),
    ]
}

fn descriptor(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
    read_only: bool,
) -> Value {
    json!({
        "name": name, "description": description,
        "inputSchema": {"type":"object","properties":properties,"additionalProperties":false,"required":required},
        "annotations":{"readOnlyHint":read_only,"destructiveHint":false,"idempotentHint":true},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_mcp_tools_are_unavailable_in_the_butler_profile() {
        let connector = Connector::new(Path::new("unused"));
        let list = connector
            .handle(r#"{"id":1,"method":"tools/list"}"#)
            .unwrap();
        assert!(list.contains("butler_workspace_status"));
        for name in [
            "capture",
            "send",
            "run_script",
            "butler_delegate",
            "butler_approve_text",
        ] {
            assert!(!list.contains(name));
            let call = json!({"id":2,"method":"tools/call","params":{"name":name}});
            let reply = connector.handle(&call.to_string()).unwrap();
            assert!(
                reply.contains("outside the Butler tunnel profile"),
                "{reply}"
            );
        }
    }
}
