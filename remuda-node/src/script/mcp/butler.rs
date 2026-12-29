//! Allowlisted MCP surface for an operator's private ChatGPT connection.

use super::{handle_protocol, ok_reply, serve_bounded, tool_error, tool_text};
mod event_stream;
use crate::connection::local;
use remuda_core::{
    protocol::{Request, Response},
    workspace::inbox::InboxOp,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(8);
const BUTLER: &str = "butler";
const SUBJECT: &str = "ChatGPT task";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submission {
    workspace_id: String,
    request_id: String,
    butler_instance: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThreadQuery {
    workspace_id: String,
    thread_id: String,
    before_seq: Option<u64>,
    after_seq: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultQuery {
    workspace_id: String,
    thread_id: String,
    event_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FollowUp {
    workspace_id: String,
    thread_id: String,
    request_id: String,
    butler_instance: String,
    text: String,
}

pub fn serve(socket: &Path) -> io::Result<()> {
    let connector = Connector::new(socket);
    serve_bounded(|line| connector.handle(line))
}

pub fn serve_events(socket: &Path, result_events: bool) -> io::Result<()> {
    let mut connector = Connector::new(socket);
    connector.events = true;
    connector.result_events = result_events;
    event_stream::serve(connector)
}

pub struct Connector {
    socket: PathBuf,
    events: bool,
    result_events: bool,
}

impl Connector {
    pub fn new(socket: &Path) -> Self {
        Self {
            socket: socket.to_owned(),
            events: false,
            result_events: false,
        }
    }

    fn handle(&self, line: &str) -> Option<String> {
        handle_protocol(
            line,
            "remuda-butler",
            || Ok(tools(self.events, self.result_events)),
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
            Some("butler_task_thread") if !self.events && args.get("after_seq").is_some() => {
                Err("invalid Butler task arguments".into())
            }
            Some("butler_task_thread") => self.thread(decode(args)?),
            Some("butler_task_result") if self.result_events => {
                let query: ResultQuery = decode(args)?;
                self.task_result(query.workspace_id, query.thread_id, Some(query.event_id))
            }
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
        let mailbox = self.mail(
            None,
            InboxOp::Archive {
                after_seq: None,
                member_id: None,
                thread_id: None,
            },
            None,
        );
        Ok(json!({
            "butler": if instance.is_some() { "available" } else { "unavailable" },
            "butler_instance": instance,
            "operator_inbox": if mailbox.is_ok() { "ready" } else { "unavailable" },
            "workspace_id": mailbox.as_ref().ok().and_then(|value| value["workspace_id"].as_str()),
            "inbox_diagnostic": mailbox.err(),
        }))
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
        self.write(op, &draft.workspace_id, &draft.request_id)
    }

    fn thread(&self, query: ThreadQuery) -> Result<Value, String> {
        self.mail(
            Some(query.workspace_id),
            InboxOp::History {
                session: None,
                instance_id: None,
                node: None,
                thread_id: Some(query.thread_id),
                before_seq: query.before_seq,
                after_seq: query.after_seq,
            },
            None,
        )
    }

    fn follow_up(&self, follow_up: FollowUp) -> Result<Value, String> {
        let draft = Submission {
            workspace_id: follow_up.workspace_id,
            request_id: follow_up.request_id,
            butler_instance: follow_up.butler_instance,
            text: follow_up.text,
        };
        validate_submission(&draft)?;
        let op = InboxOp::Reply {
            session: BUTLER.into(),
            instance_id: draft.butler_instance,
            node: None,
            message_id: follow_up.thread_id,
            text: draft.text,
        };
        self.write(op, &draft.workspace_id, &draft.request_id)
    }

    fn task_result(
        &self,
        workspace_id: String,
        thread_id: String,
        event_id: Option<String>,
    ) -> Result<Value, String> {
        let result = self.mail(
            Some(workspace_id),
            InboxOp::ButlerTaskResult {
                thread_id,
                event_id: event_id.clone(),
            },
            None,
        )?;
        if let Some(expected_id) = event_id {
            let text = result["text"]
                .as_str()
                .ok_or("Task result is unavailable")?;
            let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
            if result["event_id"] != expected_id || result["sha256"] != digest {
                return Err("Task result does not match the reviewed copy".into());
            }
        }
        Ok(result)
    }

    fn write(
        &self,
        operation: InboxOp,
        workspace: &str,
        request_id: &str,
    ) -> Result<Value, String> {
        let response = self.mail(
            Some(workspace.to_owned()),
            operation,
            Some(format!("butler_mcp_{request_id}")),
        )?;
        let id = response["message_id"]
            .as_str()
            .ok_or("Butler did not return a message ID")?;
        Ok(json!({"status":"accepted", "message_id":id, "request_id":request_id}))
    }

    fn mail(
        &self,
        workspace_id: Option<String>,
        operation: InboxOp,
        request_id: Option<String>,
    ) -> Result<Value, String> {
        self.request(Request::LocalButlerInbox {
            workspace_id,
            operation,
            request_id,
        })
    }

    fn request(&self, request: Request) -> Result<Value, String> {
        let write =
            matches!(&request, Request::LocalButlerInbox { operation, .. } if operation.is_write());
        match local::request_with_timeout(&self.socket, &request, TIMEOUT) {
            Ok(Response::Value(raw)) => serde_json::from_str(&raw)
                .map_err(|_| "Butler returned an invalid inbox response".into()),
            Ok(Response::Error(error)) if error.contains("different content") =>
                Err("this request ID is already associated with different content".into()),
            Ok(Response::Error(error)) if error.contains("not the current registered Butler instance") =>
                Err("that Butler instance is no longer current; fetch status before starting a new request".into()),
            Ok(Response::Error(error)) if error.contains("the Butler workspace has changed") =>
                Err("the pinned Butler workspace has changed; check the original connection".into()),
            Ok(Response::Error(error)) if error.contains("outside the ChatGPT Butler task scope") =>
                Err("this thread is outside the ChatGPT Butler task scope".into()),
            Ok(Response::Error(error)) if error.contains("Task result is unavailable to this publication")
                || error.contains("Task result test publication is disabled") =>
                Err("the scoped Butler task result grant is unavailable".into()),
            Ok(Response::Error(error)) if error.contains("upgrade Butler") =>
                Err("the scoped Butler task inbox is unavailable; upgrade Butler".into()),
            Ok(Response::Error(_)) => Err("the local Butler operator inbox did not accept the operation".into()),
            Err(_) if write => Err("the local daemon did not confirm the operation; reuse the same request ID and arguments if retrying".into()),
            Err(_) => Err("the local Butler inbox could not be reached; check the original connection".into()),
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

fn tools(events: bool, result_events: bool) -> Vec<Value> {
    let workspace_id = json!({"type":"string","description":"Copy from workspace status. Keep it with the task and reuse it on reconnect and retry."});
    let request_id =
        json!({"type":"string","description":"Generate once per request. Reuse it on retries."});
    let instance = json!({"type":"string","description":"Copy from workspace status. Keep it unchanged on retries."});
    let text =
        json!({"type":"string","description":"Task, context, or follow-up in the user's words."});
    let thread_id = json!({"type":"string","description":"The original message_id returned when the task was accepted."});
    let mut thread_query = json!({"workspace_id": workspace_id, "thread_id": thread_id,
        "before_seq":{"type":"integer","minimum":1}});
    if events {
        thread_query["after_seq"] = json!({"type":"integer","minimum":0});
    }
    let mut tools = vec![
        descriptor(
            "butler_workspace_status",
            "Get Butler and inbox availability on this node. Keep the workspace_id and use the current butler_instance for new tasks.",
            json!({}),
            &[],
            true,
        ),
        descriptor(
            "butler_submit_task",
            "Hand a request to the local Butler inbox. Accepted means stored, not started. Reuse every argument when retrying.",
            json!({"workspace_id": workspace_id, "request_id": request_id, "butler_instance": instance, "text": text}),
            &["workspace_id", "request_id", "butler_instance", "text"],
            false,
        ),
        descriptor(
            "butler_task_thread",
            "Read a ChatGPT Butler task and Butler's direct operator reports. Accepted is an inbox receipt. Use previous_before_seq for an older page.",
            thread_query,
            &["workspace_id", "thread_id"],
            true,
        ),
        descriptor(
            "butler_follow_up",
            "Add a message to a ChatGPT Butler task thread. Reuse every argument when retrying.",
            json!({"workspace_id": workspace_id, "thread_id": thread_id, "request_id": request_id, "butler_instance": instance, "text": text}),
            &[
                "workspace_id",
                "thread_id",
                "request_id",
                "butler_instance",
                "text",
            ],
            false,
        ),
    ];
    if result_events {
        tools.push(descriptor(
            "butler_task_result",
            "Read exactly one reviewed result granted on this thread and identified by its event ID.",
            json!({"workspace_id":workspace_id,"thread_id":thread_id,"event_id":{"type":"string"}}),
            &["workspace_id", "thread_id", "event_id"],
            true,
        ));
    }
    tools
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
        assert!(!list.contains("after_seq"));
        for after_seq in [json!(0), Value::Null] {
            let read = json!({"id":2,"method":"tools/call","params":{"name":"butler_task_thread",
                "arguments":{"workspace_id":"unused","thread_id":"unused","after_seq":after_seq}}});
            let reply = connector.handle(&read.to_string()).unwrap();
            assert!(reply.contains("invalid Butler task arguments"), "{reply}");
        }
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
