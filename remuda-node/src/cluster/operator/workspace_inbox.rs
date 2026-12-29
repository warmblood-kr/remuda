//! Execute a Butler workspace composition plan through existing Inbox grants.

use super::inbox;
use crate::cluster::membership::{nodes, registry::NodeState};
use crate::script::{
    image::{CallerContext, CallerKind, Image},
    workspace_inbox::Step,
};
use remuda_core::{
    protocol::Response,
    workspace::{
        cluster_inbox::{HistoryDirection, WorkspaceInboxOp, STANDALONE_INBOX},
        inbox::InboxOp,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    io,
    time::{Duration, Instant},
};

const DENIED: &str = "operator inbox access denied";
const READ_CONCURRENCY: usize = 4;
const READ_BUDGET: Duration = Duration::from_secs(5);
// Allow for the inner JSON to be quoted again on a paired transport.
const PAGE_BUDGET: usize = 1536 * 1024;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Call {
    source: String,
    operation: InboxOp,
    request_id: Option<String>,
}

pub(crate) fn local(image: &Image, caller: CallerContext, request: WorkspaceInboxOp) -> Response {
    if !matches!(caller.kind, CallerKind::Outside) {
        return Response::error(DENIED);
    }
    let result = (|| {
        let (local, sources) = inbox::native_workspace_sources()?;
        Ok::<_, io::Error>(execute(
            image,
            request,
            sources,
            Some(&local),
            |call, deadline| {
                if call.source == local {
                    return Ok(image
                        .paired_inbox(
                            call.operation.clone(),
                            inbox::configured_owner_mailbox()?,
                            call.request_id.as_deref(),
                        )
                        .map_or_else(Response::error, Response::Value));
                }
                inbox::route_native(
                    &call.source,
                    call.operation.clone(),
                    call.request_id.as_deref(),
                    deadline,
                )
            },
        ))
    })();
    result.unwrap_or_else(|error| Response::error(error.to_string()))
}

pub(super) fn paired(
    image: &Image,
    key: &[u8],
    owner: Option<&inbox::Home>,
    relay: &inbox::RelayDispatch,
    request: WorkspaceInboxOp,
) -> io::Result<Response> {
    if matches!(&request, WorkspaceInboxOp::Scoped { operation, .. }
        if operation.native_reply_source().is_some())
    {
        return Ok(Response::error(DENIED));
    }
    let routes = inbox::paired_routes(key, owner.is_some())?;
    Ok(execute(
        image,
        request,
        routes.destinations,
        routes.legacy_home.as_deref(),
        |call, deadline| {
            let payload = serde_json::to_vec(&inbox::InboxRequest {
                home: &call.source,
                operation: call.operation.clone(),
                request_id: call.request_id.as_deref(),
            })?;
            match inbox::route(key, &payload, owner, relay, deadline)? {
                inbox::PairedReply::Outcome(response) => Ok(response),
                inbox::PairedReply::HomeConnectionLost => Ok(Response::Uncertain),
            }
        },
    ))
}

pub(super) fn admitted_sources() -> io::Result<(String, Vec<String>)> {
    let Some(snapshot) = nodes::snapshot()? else {
        return Ok((STANDALONE_INBOX.into(), vec![STANDALONE_INBOX.into()]));
    };
    let local = snapshot.identity.node_fp.clone();
    let peers = snapshot
        .entries()
        .iter()
        .filter(|node| node.state == NodeState::Admitted)
        .map(|node| node.node_fp.clone())
        .collect();
    Ok((local, peers))
}

fn approved(request: &WorkspaceInboxOp, sources: &[String], calls: &[Call]) -> bool {
    let mut seen = BTreeSet::new();
    calls.iter().all(|call| {
        sources.contains(&call.source)
            && seen.insert(&call.source)
            && match (request, &call.operation) {
                (
                    WorkspaceInboxOp::History {
                        direction, cursors, ..
                    }
                    | WorkspaceInboxOp::SessionHistory {
                        direction, cursors, ..
                    },
                    InboxOp::History {
                        session,
                        instance_id,
                        node,
                        thread_id: None,
                        before_seq,
                        after_seq,
                    },
                ) => {
                    let scope_matches = match request {
                        WorkspaceInboxOp::SessionHistory { target, .. } => {
                            target.sources.get(&call.source).is_some_and(|source| {
                                session.as_ref() == Some(&target.session)
                                    && instance_id.as_ref() == Some(&target.instance_id)
                                    && *node == source.node
                            })
                        }
                        _ => session.is_none() && instance_id.is_none() && node.is_none(),
                    };
                    let cursor = cursors.get(&call.source);
                    scope_matches
                        && call.request_id.is_none()
                        && match direction {
                            HistoryDirection::Older => {
                                after_seq.is_none()
                                    && before_seq.is_some()
                                    && *before_seq == cursor.and_then(|cursor| cursor.before_seq)
                            }
                            HistoryDirection::Newer => {
                                before_seq.is_none()
                                    && *after_seq == cursor.and_then(|cursor| cursor.newest_seq)
                            }
                            _ => before_seq.is_none() && after_seq.is_none(),
                        }
                }
                (
                    WorkspaceInboxOp::ReplyEvents { cursors, .. },
                    InboxOp::ReplyEvents { after_seq, watched },
                ) => {
                    let cursor = cursors.get(&call.source);
                    call.request_id.is_none()
                        && *after_seq == cursor.and_then(|cursor| cursor.after_seq)
                        && watched.as_slice()
                            == cursor
                                .map(|cursor| cursor.watched.as_slice())
                                .unwrap_or_default()
                }
                (
                    WorkspaceInboxOp::ReplyAll {
                        source,
                        message_id,
                        text,
                        request_id,
                    },
                    InboxOp::ReplyAll {
                        message_id: planned_id,
                        text: planned_text,
                    },
                ) => {
                    source == &call.source
                        && message_id == planned_id
                        && text == planned_text
                        && Some(request_id) == call.request_id.as_ref()
                }
                (
                    WorkspaceInboxOp::Scoped {
                        source,
                        operation,
                        request_id,
                    },
                    planned,
                ) => {
                    source.as_deref() == Some(&call.source)
                        && WorkspaceInboxOp::allows_scoped(operation)
                        && operation == planned
                        && operation
                            .pinned_source()
                            .is_none_or(|source| source == call.source)
                        && request_id == &call.request_id
                        && (!operation.is_write() || request_id.is_some())
                }
                _ => false,
            }
    })
}

fn execute(
    image: &Image,
    mut request: WorkspaceInboxOp,
    mut sources: Vec<String>,
    default_home: Option<&str>,
    dispatch: impl Fn(&Call, Option<Instant>) -> io::Result<Response> + Sync,
) -> Response {
    let only = match &request {
        WorkspaceInboxOp::History { only_sources, .. }
        | WorkspaceInboxOp::SessionHistory { only_sources, .. }
        | WorkspaceInboxOp::ReplyEvents { only_sources, .. } => only_sources.as_ref(),
        _ => None,
    };
    if let Some(only) = only {
        sources.retain(|source| only.contains(source));
    }
    if let WorkspaceInboxOp::SessionHistory { target, .. } = &request {
        sources.retain(|source| target.sources.contains_key(source));
    }
    if let WorkspaceInboxOp::Scoped {
        source,
        operation,
        request_id,
    } = &mut request
    {
        if !WorkspaceInboxOp::allows_scoped(operation)
            || (operation.is_write() && request_id.is_none())
        {
            return Response::error("unsupported scoped Inbox operation");
        }
        if let Some(pinned) = operation.pinned_source() {
            if source.as_deref() != Some(pinned) {
                return Response::error(DENIED);
            }
        } else if source.is_none() {
            *source = default_home.map(str::to_owned);
        }
    }
    let args = json!(request);
    let scope = json!(sources);
    let calls: Vec<Call> = match image
        .workspace_inbox_step(Step::Plan(args.clone(), scope.clone()))
        .and_then(|plan| {
            serde_json::from_str::<Vec<Call>>(&plan).map_err(|error| error.to_string())
        }) {
        Ok(calls) if approved(&request, &sources, &calls) => calls,
        Ok(_) => return Response::error("Butler proposed an invalid Inbox operation"),
        Err(error) => return Response::error(error),
    };
    let write = request.is_write();
    let overview = matches!(
        request,
        WorkspaceInboxOp::History { .. }
            | WorkspaceInboxOp::SessionHistory { .. }
            | WorkspaceInboxOp::ReplyEvents { .. }
    );
    let outcomes = dispatch_calls(&calls, &request, overview, dispatch, Instant::now);
    let result =
        image.workspace_inbox_step(Step::Finish(args, json!(calls), json!(outcomes), scope));
    match result {
        Ok(value) if overview => match serde_json::from_str::<Value>(&value) {
            Ok(mut page) if page.is_object() => {
                page["default_home"] = json!(default_home);
                Response::Value(page.to_string())
            }
            _ => Response::error("Butler returned an invalid workspace Inbox page"),
        },
        Ok(value) => Response::Value(value),
        Err(_) if write && !calls.is_empty() => Response::Uncertain,
        Err(error) => Response::error(error),
    }
}

fn dispatch_calls(
    calls: &[Call],
    request: &WorkspaceInboxOp,
    overview: bool,
    dispatch: impl Fn(&Call, Option<Instant>) -> io::Result<Response> + Sync,
    now: impl Fn() -> Instant,
) -> Vec<Value> {
    let write = request.is_write();
    let mut remaining = PAGE_BUDGET;
    let deadline = now() + READ_BUDGET;
    // This budget covers peer transport for passive, operator-wide History.
    // The local Lua image still runs its own Inbox jobs through its FIFO.
    let peer_deadline = matches!(request, WorkspaceInboxOp::History { .. }).then_some(deadline);
    let mut outcomes = Vec::with_capacity(calls.len());
    for batch in calls.chunks(READ_CONCURRENCY) {
        if !write && (remaining == 0 || now() >= deadline) {
            outcomes.resize(calls.len(), json!({"status":"deferred"}));
            break;
        }
        let results = std::thread::scope(|scope| {
            let tasks: Vec<_> = batch
                .iter()
                .map(|call| scope.spawn(|| dispatch(call, peer_deadline)))
                .collect();
            tasks
                .into_iter()
                .map(|task| {
                    task.join()
                        .unwrap_or_else(|_| Err(io::Error::other("Inbox worker stopped")))
                })
                .collect::<Vec<_>>()
        });
        outcomes.extend(
            results
                .into_iter()
                .map(|result| encode_outcome(result, write, overview, &mut remaining)),
        );
    }
    outcomes
}

fn encode_outcome(
    result: io::Result<Response>,
    write: bool,
    overview: bool,
    remaining: &mut usize,
) -> Value {
    match result {
        Ok(Response::Value(value)) if value.len() <= *remaining => {
            *remaining -= value.len();
            match serde_json::from_str::<Value>(&value) {
                Ok(value) if value.is_object() => json!({"status":"ok", "value":value}),
                _ if write => json!({"status":"uncertain"}),
                _ => json!({"status":"unavailable"}),
            }
        }
        Ok(Response::Error(reason)) if write && reason == DENIED => json!({"status":"uncertain"}),
        Ok(Response::Error(reason)) if !overview => json!({"status":"rejected", "reason":reason}),
        Ok(Response::Error(message)) => {
            let failure = remuda_client_core::inbox::Failure {
                message,
                uncertain: false,
            };
            if failure.history_unsupported() {
                json!({"status":"legacy"})
            } else {
                json!({"status":"rejected"})
            }
        }
        _ if write => json!({"status":"uncertain"}),
        Ok(Response::Value(value)) if value.len() > PAGE_BUDGET => json!({"status":"legacy"}),
        Ok(Response::Value(_)) => json!({"status":"deferred"}),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => json!({"status":"denied"}),
        _ => json!({"status":"unavailable"}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remuda_core::workspace::cluster_inbox::HistoryCursor;
    use std::collections::BTreeMap;

    #[test]
    fn composed_history_keeps_one_deadline_and_distinguishes_unstarted_sources() {
        use std::sync::atomic::{AtomicU64, Ordering};

        let start = Instant::now();
        let tick = AtomicU64::new(0);
        let request = WorkspaceInboxOp::History {
            direction: HistoryDirection::Recent,
            cursors: BTreeMap::new(),
            only_sources: None,
        };
        let calls = (0..9)
            .map(|index| Call {
                source: index.to_string(),
                operation: InboxOp::History {
                    session: None,
                    instance_id: None,
                    node: None,
                    thread_id: None,
                    before_seq: None,
                    after_seq: None,
                },
                request_id: None,
            })
            .collect::<Vec<_>>();
        let outcomes = dispatch_calls(
            &calls,
            &request,
            true,
            |call, deadline| {
                assert_eq!(deadline, Some(start + READ_BUDGET));
                match call.source.as_str() {
                    "0" => {
                        tick.fetch_max(3000, Ordering::Relaxed);
                    }
                    "4" => {
                        tick.fetch_max(READ_BUDGET.as_millis() as u64, Ordering::Relaxed);
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    "8" => panic!("a source started after the deadline"),
                    _ => {}
                }
                Ok(Response::Value(r#"{"messages":[]}"#.into()))
            },
            || start + Duration::from_millis(tick.load(Ordering::Relaxed)),
        );
        let statuses = outcomes
            .iter()
            .map(|outcome| outcome["status"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            statuses,
            [
                "ok",
                "ok",
                "ok",
                "ok",
                "unavailable",
                "ok",
                "ok",
                "ok",
                "deferred"
            ],
        );
    }

    #[test]
    fn a_read_that_cannot_fit_alone_does_not_get_deferred_forever() {
        let mut remaining = PAGE_BUDGET;
        let big = || Ok(Response::Value("a".repeat(PAGE_BUDGET + 1)));
        assert_eq!(
            encode_outcome(big(), false, true, &mut remaining)["status"],
            "legacy"
        );
        assert_eq!(
            encode_outcome(big(), true, false, &mut remaining)["status"],
            "uncertain"
        );
        remaining = 10;
        let valid = Ok(Response::Value(r#"{"messages":[]}"#.into()));
        assert_eq!(
            encode_outcome(valid, false, true, &mut remaining)["status"],
            "deferred"
        );
    }

    #[test]
    fn a_write_uses_the_exact_authorized_source_anchor_and_request_id() {
        let request = WorkspaceInboxOp::ReplyAll {
            source: "one".into(),
            message_id: "anchor".into(),
            text: "reply".into(),
            request_id: "stable".into(),
        };
        let mut plan = vec![Call {
            source: "one".into(),
            operation: InboxOp::ReplyAll {
                message_id: "anchor".into(),
                text: "reply".into(),
            },
            request_id: Some("stable".into()),
        }];
        assert!(approved(&request, &["one".into()], &plan));
        assert!(!approved(&request, &["two".into()], &plan));
        plan.push(plan[0].clone());
        assert!(!approved(&request, &["one".into()], &plan));
        plan.pop();
        plan[0].request_id = Some("different".into());
        assert!(!approved(&request, &["one".into()], &plan));
    }

    #[test]
    fn history_plan_cannot_read_threads_or_reuse_a_different_sources_cursor() {
        let request = WorkspaceInboxOp::History {
            direction: HistoryDirection::Older,
            only_sources: None,
            cursors: BTreeMap::from([
                (
                    "one".into(),
                    HistoryCursor {
                        loaded: true,
                        before_seq: Some(7),
                        newest_seq: Some(10),
                    },
                ),
                (
                    "two".into(),
                    HistoryCursor {
                        loaded: true,
                        before_seq: Some(25),
                        newest_seq: Some(30),
                    },
                ),
            ]),
        };
        let mut call = Call {
            source: "two".into(),
            operation: InboxOp::History {
                session: None,
                instance_id: None,
                node: None,
                thread_id: None,
                before_seq: Some(25),
                after_seq: None,
            },
            request_id: None,
        };
        assert!(approved(
            &request,
            &["one".into(), "two".into()],
            &[call.clone()]
        ));
        call.source = "one".into();
        assert!(!approved(
            &request,
            &["one".into(), "two".into()],
            &[call.clone()]
        ));
        if let InboxOp::History {
            before_seq,
            thread_id,
            ..
        } = &mut call.operation
        {
            *before_seq = Some(7);
            *thread_id = Some("thread".into());
        }
        assert!(!approved(&request, &["one".into()], &[call]));
    }
}
