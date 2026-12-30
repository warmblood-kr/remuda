use super::{Connector, ThreadQuery};
mod task_result;
use crate::script::mcp::{error_reply, ok_reply};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{self, BufRead, Read, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const VERSION: &str = "2026-07-28";
const EXTENSION: &str = "io.modelcontextprotocol/events";
const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_ID: &str = "io.modelcontextprotocol/subscriptionId";
const MAX_STREAMS: usize = 4;
const MAX_LINE: u64 = 128 * 1024;
const KINDS: [(&str, &str, &[&str]); 3] = [
    (
        "reply",
        "Direct reply from the addressed Butler.",
        &["in_reply_to", "text"],
    ),
    (
        "delivered",
        "Instruction committed to the addressed Butler inbox.",
        &[],
    ),
    (
        "read",
        "A stored read receipt from the addressed Butler.",
        &["receipt_of"],
    ),
];

type StreamMap = Arc<Mutex<BTreeMap<String, Arc<AtomicBool>>>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    workspace_id: String,
    thread_id: String,
}

#[derive(Deserialize)]
struct Subscription {
    name: String,
    arguments: Filter,
    cursor: Option<String>,
    #[serde(rename = "maxAgeMs")]
    max_age_ms: Option<u64>,
    #[serde(rename = "heartbeatMs")]
    heartbeat_ms: Option<u64>,
}

impl Subscription {
    fn page(&self, connector: &Connector, after: Option<u64>) -> Result<Value, String> {
        connector.thread(ThreadQuery {
            workspace_id: self.arguments.workspace_id.clone(),
            thread_id: self.arguments.thread_id.clone(),
            before_seq: None,
            // Butler's opt-in history query uses this value for the live edge.
            after_seq: Some(after.unwrap_or(i64::MAX as u64)),
        })
    }

    fn cursor_key(&self) -> String {
        let data = json!([
            self.name,
            self.arguments.workspace_id,
            self.arguments.thread_id
        ]);
        format!("{:x}", Sha256::digest(data.to_string().as_bytes()))
    }
}

pub(super) fn serve(connector: Connector) -> io::Result<()> {
    let connector = Arc::new(connector);
    let streams = StreamMap::default();
    let mut input = io::stdin().lock();
    loop {
        let mut line = String::new();
        let size = Read::by_ref(&mut input)
            .take(MAX_LINE + 1)
            .read_line(&mut line)?;
        if size == 0 {
            return Ok(());
        }
        if size as u64 > MAX_LINE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "MCP frame too large",
            ));
        }
        let parsed = serde_json::from_str::<Value>(&line).unwrap_or_default();
        let method = parsed["method"].as_str().unwrap_or_default();
        let params = &parsed["params"];
        if method == "notifications/cancelled" {
            let token = params["requestId"].to_string();
            if let Some(cancel) = streams.lock().unwrap().get(&token) {
                cancel.store(true, Ordering::Release);
            }
            continue;
        }
        let id = parsed.get("id").cloned().unwrap_or(Value::Null);
        let modern = params["_meta"][META_VERSION] == VERSION;
        let reply = match (method, modern) {
            ("server/discover", _) if !id.is_null() => Some(ok_reply(
                id,
                json!({
                    "resultType":"complete", "supportedVersions":[VERSION],
                    "capabilities":{"tools":{},"extensions":{EXTENSION:{}}},
                    "ttlMs":0, "cacheScope":"private",
                    "_meta":{"io.modelcontextprotocol/serverInfo":{"name":"remuda-butler","version":crate::distribution::BUILD_VERSION}}
                }),
            )),
            ("events/list", true) if !id.is_null() => Some(if params["cursor"].is_null() {
                ok_reply(id, list(connector.result_events))
            } else {
                error_reply(id, -32602, "the event catalog has one page")
            }),
            ("events/stream", true) if id.is_string() || id.is_number() => {
                start(&connector, &streams, id, params.clone())
            }
            ("tools/list" | "tools/call" | "ping", true) => connector.handle(&line).map(|reply| {
                let mut reply: Value = serde_json::from_str(&reply).expect("JSON-RPC reply");
                if reply["result"].is_object() {
                    reply["result"]["resultType"] = json!("complete");
                }
                reply.to_string()
            }),
            _ => connector.handle(&line),
        };
        if let Some(reply) = reply {
            output(&reply, None)?;
        }
    }
}

fn start(
    connector: &Arc<Connector>,
    streams: &StreamMap,
    id: Value,
    params: Value,
) -> Option<String> {
    let Ok(subscription) = serde_json::from_value::<Subscription>(params) else {
        return Some(error_reply(id, -32602, "invalid subscription arguments"));
    };
    let kind = KINDS
        .iter()
        .map(|(kind, _, _)| *kind)
        .find(|kind| subscription.name.strip_prefix("butler.inbox.") == Some(*kind));
    let result = connector.result_events && subscription.name == task_result::NAME;
    if kind.is_none() && !result {
        return Some(error_reply(id, -32023, "unknown event"));
    }
    if result && subscription.cursor.is_some() && subscription.max_age_ms.is_some() {
        return Some(error_reply(
            id,
            -32026,
            "Task result replay uses its exact event cursor",
        ));
    }
    let key = id.to_string();
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut active = streams.lock().unwrap();
        if active.len() >= MAX_STREAMS || active.contains_key(&key) {
            return Some(error_reply(
                id,
                -32025,
                "subscription limit or duplicate request ID",
            ));
        }
        active.insert(key.clone(), cancel.clone());
    }
    let connector = connector.clone();
    let streams = streams.clone();
    thread::spawn(move || {
        let _ = match kind {
            Some(kind) => run(&connector, &subscription, kind, &id, &cancel),
            None => task_result::run(&connector, &subscription, &id, &cancel),
        };
        let mut active = streams.lock().unwrap();
        if active
            .get(&key)
            .is_some_and(|current| Arc::ptr_eq(current, &cancel))
        {
            active.remove(&key);
        }
    });
    None
}

fn run(
    connector: &Connector,
    sub: &Subscription,
    kind: &str,
    id: &Value,
    cancel: &AtomicBool,
) -> io::Result<()> {
    let emit = |line: &str| output(line, Some(cancel));
    let head = match sub.page(connector, None) {
        Ok(page) => page["newest_seq"].as_u64(),
        Err(error) if refused(&error) => return emit(&error_reply(id.clone(), -32024, &error)),
        Err(error) => return emit(&error_reply(id.clone(), -32603, &error)),
    };
    let Some(head) = head else {
        return emit(&error_reply(
            id.clone(),
            -32026,
            "upgrade Butler to read task event positions",
        ));
    };
    let key = sub.cursor_key();
    let Some(position) = cursor_position(sub.cursor.as_deref(), &key, head) else {
        return emit(&error_reply(
            id.clone(),
            -32602,
            "cursor does not belong to this subscription",
        ));
    };
    let (mut position, truncated) = match (sub.cursor.as_ref(), sub.max_age_ms) {
        (Some(_), Some(age)) => replay_floor(connector, sub, kind, position, head, age),
        _ => (position, false),
    };
    let heartbeat = sub.heartbeat_ms.unwrap_or(30_000).clamp(1000, 30_000);
    if cancel.load(Ordering::Acquire) {
        return Ok(());
    }
    notify(
        cancel,
        id,
        "active",
        json!({
            "cursor":format!("{key}:{position}"), "truncated":truncated, "heartbeatMs":heartbeat
        }),
    )?;
    let mut last = Instant::now();
    while !cancel.load(Ordering::Acquire) {
        match sub.page(connector, Some(position)) {
            Ok(page) => {
                if let Some(events) = page["events"].as_array() {
                    for event in events {
                        if cancel.load(Ordering::Acquire) {
                            return Ok(());
                        }
                        if event["kind"] != kind {
                            continue;
                        }
                        let Some(seq) = event["seq"].as_u64().filter(|seq| *seq > position) else {
                            continue;
                        };
                        notify(
                            cancel,
                            id,
                            "event",
                            occurrence(sub, kind, event, &format!("{key}:{seq}")),
                        )?;
                        position = seq;
                        last = Instant::now();
                    }
                }
                position = position.max(page["newest_seq"].as_u64().unwrap_or(position));
            }
            Err(error) if refused(&error) && !cancel.load(Ordering::Acquire) => {
                notify(
                    cancel,
                    id,
                    "terminated",
                    json!({"error":{"code":-32024,"message":error}}),
                )?;
                return emit(&ok_reply(
                    id.clone(),
                    json!({"resultType":"complete","_meta":{META_ID:id}}),
                ));
            }
            Err(error) if !cancel.load(Ordering::Acquire) => {
                notify(
                    cancel,
                    id,
                    "error",
                    json!({"error":{"code":-32603,"message":error}}),
                )?;
                last = Instant::now();
            }
            Err(_) => return Ok(()),
        }
        if !cancel.load(Ordering::Acquire) && last.elapsed() >= Duration::from_millis(heartbeat) {
            notify(
                cancel,
                id,
                "heartbeat",
                json!({"cursor":format!("{key}:{position}")}),
            )?;
            last = Instant::now();
        }
        thread::sleep(Duration::from_millis(500));
    }
    Ok(())
}

fn cursor_position(cursor: Option<&str>, key: &str, head: u64) -> Option<u64> {
    let Some(cursor) = cursor else {
        return Some(head);
    };
    cursor
        .strip_prefix(key)?
        .strip_prefix(':')?
        .parse::<u64>()
        .ok()
        .filter(|seq| *seq <= head)
}

fn occurrence(sub: &Subscription, kind: &str, event: &Value, cursor: &str) -> Value {
    let mut data = json!({
        "workspace_id": sub.arguments.workspace_id, "thread_id": sub.arguments.thread_id,
        "message_id": event["message_id"]
    });
    if kind == "reply" {
        data["in_reply_to"] = event["in_reply_to"].clone();
        data["text"] = json!(event["text"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(8192)
            .collect::<String>());
    } else if kind == "read" {
        data["receipt_of"] = event["receipt_of"].clone();
    }
    json!({
        "name":sub.name, "eventId":format!("evt_{}",event["message_id"].as_str().unwrap_or_default()),
        "timestamp": event["created_at"], "cursor":cursor, "data":data
    })
}

fn replay_floor(
    connector: &Connector,
    sub: &Subscription,
    kind: &str,
    start: u64,
    head: u64,
    age: u64,
) -> (u64, bool) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let floor = now.saturating_sub(u128::from(age));
    let mut position = start;
    let mut skipped = false;
    for _ in 0..16 {
        if position >= head {
            return (position, skipped);
        }
        let previous = position;
        let Ok(page) = sub.page(connector, Some(position)) else {
            return (head, true);
        };
        for event in page["events"].as_array().into_iter().flatten() {
            if event["kind"] != kind {
                continue;
            }
            if event["created_epoch"]
                .as_u64()
                .is_some_and(|time| u128::from(time) * 1000 >= floor)
            {
                return (position, skipped);
            }
            position = position.max(event["seq"].as_u64().unwrap_or(position));
            skipped = true;
        }
        let Some(next) = page["newest_seq"].as_u64() else {
            return (position, skipped);
        };
        if next <= previous {
            return (head, true);
        }
        position = next;
    }
    (head, true)
}

fn refused(error: &str) -> bool {
    error.contains("outside the ChatGPT Butler task scope")
        || error.contains("pinned Butler workspace has changed")
}

fn output(line: &str, cancel: Option<&AtomicBool>) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Ok(());
    }
    writeln!(stdout, "{line}")?;
    stdout.flush()
}

fn notify(cancel: &AtomicBool, id: &Value, kind: &str, mut params: Value) -> io::Result<()> {
    params["_meta"] = json!({META_ID:id});
    output(
        &json!({"jsonrpc":"2.0","method":format!("notifications/events/{kind}"),"params":params})
            .to_string(),
        Some(cancel),
    )
}

fn list(result_events: bool) -> Value {
    let text = json!({"type":"string"});
    let mut events: Vec<_> = KINDS.iter().map(|(kind, description, extra)| {
        let mut required = vec!["workspace_id", "thread_id", "message_id"];
        required.extend_from_slice(extra);
        let properties: serde_json::Map<_, _> = required.iter().map(|key| (key.to_string(), text.clone())).collect();
        json!({"name":format!("butler.inbox.{kind}"),"description":description,"delivery":["push"],
            "inputSchema":{"type":"object","properties":{"workspace_id":text,"thread_id":text},
                "required":["workspace_id","thread_id"],"additionalProperties":false},
            "payloadSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}})
    }).collect();
    if result_events {
        events.push(task_result::descriptor());
    }
    json!({"resultType":"complete","events":events})
}
