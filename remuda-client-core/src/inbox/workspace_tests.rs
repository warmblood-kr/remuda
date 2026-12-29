use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Connection {
    legacy: AtomicUsize,
    respond: fn(&WorkspaceInboxOp) -> io::Result<Response>,
}

impl Inbox for Connection {
    fn supports(&self, _: &Selection) -> bool {
        true
    }

    fn request(&self, _: InboxOp) -> io::Result<Response> {
        panic!("workspace request used an implicit mailbox")
    }

    fn request_at(&self, source: &str, op: InboxOp, id: Option<&str>) -> io::Result<Response> {
        assert_eq!(source, "origin");
        assert!(matches!(op, InboxOp::ReplyAll { .. }));
        assert_eq!(id, Some("stable"));
        self.legacy.fetch_add(1, Ordering::Relaxed);
        Ok(Response::Value(r#"{"message_id":"legacy"}"#.into()))
    }

    fn workspace_inbox(&self, op: &WorkspaceInboxOp) -> io::Result<Response> {
        (self.respond)(op)
    }
}

#[test]
fn reply_all_does_not_fall_back_if_a_write_may_have_committed() {
    let request = Request::Group(InboxOp::ReplyAll {
        message_id: "anchor".into(),
        text: "reply".into(),
    })
    .scoped_with_request_id(InboxSource::local("origin".into()), None, "stable".into())
    .unwrap_or_else(|error| panic!("{}", error.message));
    let connection = Connection {
        legacy: AtomicUsize::new(0),
        respond: |op| {
            assert!(
                matches!(op, WorkspaceInboxOp::ReplyAll { request_id, source, .. }
                if request_id == "stable" && source == "origin")
            );
            Err(io::ErrorKind::TimedOut.into())
        },
    };
    assert!(request.execute(&connection).err().unwrap().uncertain);
    assert_eq!(connection.legacy.load(Ordering::Relaxed), 0);
    let connection = Connection {
        respond: |_| {
            Ok(Response::Error(concat!(
            "the daemon is not this build. This command is v1; the daemon: ",
            "it could not read the request: unknown variant `LocalWorkspaceInboxV1`, expected one of ...",
        ).into()))
        },
        ..connection
    };
    assert!(
        matches!(request.execute(&connection), Ok(Reply::Sent { message_id, .. }) if message_id == "legacy")
    );
    assert_eq!(connection.legacy.load(Ordering::Relaxed), 1);
}

#[test]
fn selected_inbox_keeps_the_exact_profile_scope_at_the_shared_boundary() {
    let selection = Selection {
        name: "probe".into(),
        instance: "exact".into(),
        peer: Some("peer".into()),
    };
    let request = Request::History {
        thread_id: None,
        before_seq: Some(12),
        after_seq: None,
    };
    let connection = Connection {
        legacy: AtomicUsize::new(0),
        respond: |op| {
            let WorkspaceInboxOp::Scoped {
                source,
                operation,
                request_id: None,
            } = op
            else {
                panic!("selected history was not scoped")
            };
            assert_eq!(source.as_deref(), Some("origin"));
            assert!(
                matches!(operation, InboxOp::History { session: Some(session), instance_id: Some(instance),
                node: Some(peer), before_seq: Some(12), .. }
                if session == "probe" && instance == "exact" && peer == "peer")
            );
            Ok(Response::Value(
                r#"{"status":"ok","value":{"messages":[],"previous_before_seq":9}}"#.into(),
            ))
        },
    };
    let result = request.read_at(
        &connection,
        &InboxSource::local("origin".into()),
        Some(&selection),
    );
    assert!(matches!(result, Ok(Reply::Page(page)) if page.previous_before_seq == Some(9)));
    assert_eq!(connection.legacy.load(Ordering::Relaxed), 0);
}

#[test]
fn overview_preserves_origin_coverage_and_the_gui_keeps_legacy_fallback() {
    let connection = Connection {
        legacy: AtomicUsize::new(0),
        respond: |op| {
            assert!(matches!(op, WorkspaceInboxOp::History {
                direction: HistoryDirection::Older,
                cursors,
                only_sources: None,
            } if cursors["late"].before_seq == Some(9)));
            Ok(Response::Value(
                serde_json::json!({
                    "messages": [], "topics": [], "more_newer": false,
                    "cursors": {
                        "answered": {"loaded": true, "before_seq": 1},
                        "late": {"loaded": true, "before_seq": 9}
                    },
                    "coverage": {
                        "answered": "ok", "late": "deferred", "old": "legacy",
                        "offline": "unavailable", "blocked": "denied"
                    }
                })
                .to_string(),
            ))
        },
    };
    let request = WorkspaceInboxOp::History {
        direction: HistoryDirection::Older,
        cursors: [(
            "late".into(),
            HistoryCursor {
                loaded: true,
                before_seq: Some(9),
                newest_seq: Some(33),
            },
        )]
        .into(),
        only_sources: None,
    };
    assert_eq!(
        WorkspaceHistory::load(&connection, &request)
            .err()
            .unwrap()
            .kind(),
        io::ErrorKind::Unsupported
    );
    let history = WorkspaceHistory::load_partial(&connection, &request).unwrap();
    assert_eq!(history.coverage["answered"], Coverage::Ok);
    assert_eq!(history.coverage["old"], Coverage::Legacy);
    assert_eq!(history.coverage["offline"], Coverage::Unavailable);
    assert_eq!(history.coverage["blocked"], Coverage::Denied);
    assert_eq!(history.cursors["answered"].before_seq, Some(1));
    assert_eq!(history.cursors["late"].before_seq, Some(9));
    assert!(history.into_page().messages.is_empty());
}
