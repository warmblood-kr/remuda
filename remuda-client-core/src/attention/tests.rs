use super::*;
use remuda_core::workspace::events::{AttentionReason, Event, Kind};

fn page(cursor: &str, instance: &str) -> Page {
    Page {
        active: vec![Event {
            id: "same-id".into(),
            unix_seconds: 1,
            kind: Kind::SessionAttention {
                session: "work".into(),
                instance_id: instance.into(),
                reason: AttentionReason::Permission,
            },
        }],
        cursor: Some(cursor.into()),
        continuous: true,
        ..Page::default()
    }
}

#[test]
fn a_delayed_or_failed_peer_cannot_replace_another_sources_observation() {
    let mut feed = Observations::default();
    let now = Instant::now();
    let a = Some("a".to_owned());
    let b = Some("b".to_owned());
    let assert_wait = |state: &Observations, source: &Option<String>, instance, when| {
        assert_eq!(
            state
                .reasons(source, "work", instance, when)
                .collect::<Vec<_>>(),
            [AttentionReason::Permission],
        );
    };
    feed.accept(a.clone(), &page("a1", "one"), now);
    feed.accept(b.clone(), &page("b1", "two"), now);
    let next = now + Duration::from_secs(3);
    // B timed out. No successful page means no observation and no new cursor.
    assert!(decode(Ok(Response::Error("denied".into()))).is_none());
    feed.accept(a.clone(), &page("a2", "replacement"), next);
    assert_eq!(feed.cursor(&a), Some("a2"));
    assert_eq!(feed.cursor(&b), Some("b1"));
    assert_wait(&feed, &a, "replacement", next);
    assert_wait(&feed, &b, "two", next);
    assert!(feed.reasons(&a, "work", "two", next).next().is_none());

    assert_eq!(feed.accept(a.clone(), &page("a1", "one"), now), None);
    assert_eq!(feed.cursor(&a), Some("a2"));
    let expired = now + Duration::from_secs(9);
    assert!(feed.reasons(&b, "work", "two", expired).next().is_none());
    assert!(feed.hide_unlisted(|source| source == &a));
    assert_eq!(feed.pending_count(), 1);
    assert_eq!(feed.cursor(&b), Some("b1"));
    // A reconnect with lost history can still reconcile the current waits.
    let mut reset = page("b2", "reconnected");
    reset.continuous = false;
    let newer = expired + Duration::from_secs(1);
    feed.accept(b.clone(), &reset, expired);
    assert_eq!(feed.accept(b.clone(), &reset, newer), Some(false));
    assert_wait(&feed, &b, "reconnected", newer);
    assert!(feed.reasons(&b, "work", "two", newer).next().is_none());
    assert_eq!(feed.pending_count(), 2);
    feed.accept(b.clone(), &Page::default(), newer + Duration::from_secs(1));
    assert_eq!(feed.pending_count(), 1);
    assert_eq!(feed.cursor(&a), Some("a2"));
}

#[test]
fn read_request_keeps_the_cursor_on_its_original_route() {
    assert!(
        matches!(request(None, Some("one")), Request::WorkspaceEvents { after }
        if after.as_deref() == Some("one"))
    );
    assert!(
        matches!(request(Some("peer-a"), Some("two")), Request::WorkspacePeerEvents { peer, after }
        if peer == "peer-a" && after.as_deref() == Some("two"))
    );
}
