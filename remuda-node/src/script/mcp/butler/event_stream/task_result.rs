use super::{notify, output, refused, Connector, Subscription, META_ID};
use crate::script::mcp::{error_reply, ok_reply};
use serde_json::{json, Value};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

pub(super) const NAME: &str = "butler.task.result.saved";
const EMPTY: &str = "-";

pub(super) fn descriptor() -> Value {
    let text = json!({"type":"string"});
    json!({
        "name":NAME, "description":"One reviewed result explicitly granted on the original thread.",
        "delivery":["push"],
        "inputSchema":{"type":"object","properties":{"workspace_id":text,"thread_id":text},
            "required":["workspace_id","thread_id"],"additionalProperties":false},
        "payloadSchema":{"type":"object","properties":{"workspace_id":text,"thread_id":text,
            "task_id":text,"event_id":text,"version":text,"sha256":text},
            "required":["workspace_id","thread_id","task_id","event_id","version","sha256"],
            "additionalProperties":false}
    })
}

fn valid_id(value: &str) -> bool {
    value.strip_prefix("evt_").is_some_and(|id| {
        id.len() == 26
            && id.starts_with(|ch: char| ('0'..='7').contains(&ch))
            && id
                .bytes()
                .all(|byte| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&byte))
    })
}

fn snapshot(connector: &Connector, sub: &Subscription) -> Result<Option<Value>, String> {
    let raw = connector.task_result(
        sub.arguments.workspace_id.clone(),
        sub.arguments.thread_id.clone(),
        None,
    )?;
    if raw["event_id"].is_null() {
        return Ok(None);
    }
    if raw["event_id"].as_str().is_some_and(valid_id)
        && ["task_id", "version", "sha256", "timestamp"]
            .iter()
            .all(|field| raw[*field].is_string())
    {
        return Ok(Some(raw));
    }
    Err("Butler returned an invalid result reference".into())
}

fn grant_unavailable(error: &str) -> bool {
    refused(error) || error.contains("the scoped Butler task result grant is unavailable")
}

pub(super) fn run(
    connector: &Connector,
    sub: &Subscription,
    id: &Value,
    cancel: &AtomicBool,
) -> io::Result<()> {
    let key = format!("{}:", sub.cursor_key());
    let emit = |reply: &str| output(reply, Some(cancel));
    let snapshot_error = |error: String| {
        let code = if grant_unavailable(&error) {
            -32024
        } else {
            -32603
        };
        emit(&error_reply(id.clone(), code, &error))
    };
    let head = match snapshot(connector, sub) {
        Ok(snapshot) => snapshot,
        Err(error) => return snapshot_error(error),
    };
    let head_id = head.as_ref().and_then(|data| data["event_id"].as_str());
    let mut position = match sub.cursor.as_deref() {
        None => head_id.unwrap_or(EMPTY).to_owned(),
        Some(cursor) => match cursor.strip_prefix(&key) {
            Some(EMPTY) => EMPTY.to_owned(),
            Some(saved) if valid_id(saved) => match head_id {
                Some(_) => saved.to_owned(),
                None => {
                    return emit(&error_reply(
                        id.clone(),
                        -32024,
                        "Task result grant was revoked",
                    ))
                }
            },
            _ => {
                return emit(&error_reply(
                    id.clone(),
                    -32602,
                    "cursor does not belong to this subscription",
                ))
            }
        },
    };
    let heartbeat = sub.heartbeat_ms.unwrap_or(30_000).clamp(1000, 30_000);
    if cancel.load(Ordering::Acquire) {
        return Ok(());
    }
    notify(
        cancel,
        id,
        "active",
        json!({"cursor":format!("{key}{position}"),"truncated":false,"heartbeatMs":heartbeat}),
    )?;
    let mut last = Instant::now();
    while !cancel.load(Ordering::Acquire) {
        let snapshot = snapshot(connector, sub);
        if cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        match snapshot {
            Ok(Some(result)) => {
                let result_id = result["event_id"].as_str().expect("checked result ID");
                if position != result_id {
                    notify(
                        cancel,
                        id,
                        "event",
                        json!({"name":NAME,"eventId":result_id,
                        "timestamp":result["timestamp"],"cursor":format!("{key}{result_id}"),"data":{
                            "workspace_id":sub.arguments.workspace_id,"thread_id":sub.arguments.thread_id,
                            "task_id":result["task_id"],"event_id":result_id,
                            "version":result["version"],"sha256":result["sha256"]
                        }}),
                    )?;
                    position = result_id.to_owned();
                    last = Instant::now();
                }
            }
            Ok(None) if position != EMPTY => {
                return terminate(cancel, id, "Task result grant was revoked")
            }
            Err(error) if grant_unavailable(&error) => return terminate(cancel, id, &error),
            Err(error) => {
                notify(
                    cancel,
                    id,
                    "error",
                    json!({"error":{"code":-32603,"message":error}}),
                )?;
                last = Instant::now();
            }
            Ok(None) => {}
        }
        if last.elapsed() >= Duration::from_millis(heartbeat) {
            notify(
                cancel,
                id,
                "heartbeat",
                json!({"cursor":format!("{key}{position}")}),
            )?;
            last = Instant::now();
        }
        thread::sleep(Duration::from_millis(500));
    }
    Ok(())
}

fn terminate(cancel: &AtomicBool, id: &Value, message: &str) -> io::Result<()> {
    notify(
        cancel,
        id,
        "terminated",
        json!({"error":{"code":-32024,"message":message}}),
    )?;
    output(
        &ok_reply(
            id.clone(),
            json!({"resultType":"complete","_meta":{META_ID:id}}),
        ),
        Some(cancel),
    )
}
