use super::*;

fn operator_node(label: &str) -> Node {
    Node::start_with_env(
        label,
        vec![(
            "REMUDA_BUTLER_OPERATOR_MAILBOX_ID".into(),
            INBOX_TEST_OWNER.into(),
        )],
    )
}

fn inbox_seed(node: &Node, label: &str, count: u8, read: bool) {
    seed_mail(node, label, count, read, false);
}

fn seed_mail(node: &Node, label: &str, count: u8, read: bool, one_thread: bool) {
    let script = format!(
        r#"
        local db = assert(remuda._butler_simple_inbox).db
        local owner = {INBOX_TEST_OWNER:?}
        local storage = remuda._butler_mail.storage_key(owner)
        local agent = assert(remuda._butler_bus.agents.butler)
        for i = 1, {count} do
          local id = string.format('01ARZ3NDEKTSV4RRFFQ69G5F%02d', i)
          local root = {one_thread} and '01ARZ3NDEKTSV4RRFFQ69G5F01' or id
          local envelope = remuda.json.encode({{
            id = id, created_at = '2026-12-23T01:00:00Z', subject = 'Fixture Chat',
            references = root ~= id and {{root}} or nil,
            in_reply_to = root ~= id and root or nil,
            read_receipt = true, from = {{id=agent.id, alias='butler', kind='agent',
              host='local', session=agent.session_name, instance_id=agent.instance_id}},
            to = {{{{id=owner, kind='operator', alias='operator', host='local'}}}},
          }})
          assert(db:exec([[INSERT INTO simple_inbox (recipient, message_id, envelope, body, delivery, is_read)
            VALUES (?, ?, ?, ?, '{{}}', ?)]], {{storage, id, envelope, {label:?} .. '-' .. i, {read}}}))
        end
    "#,
        read = u8::from(read)
    );
    eval_node(node, &script);
}

fn sqlite_state(node: &Node) -> String {
    eval_node(
        node,
        r#"
      local db = assert(remuda._butler_simple_inbox).db
      local rows = assert(db:query('SELECT recipient, message_id, is_read FROM simple_inbox ORDER BY seq'))
      local receipts = assert(db:query('SELECT count(*) AS count FROM read_receipt_intents'))
      return remuda.json.encode({rows=rows, receipts=receipts[1].count})
    "#,
    )
}

fn overview_tui(node: &Node, target: Option<&str>) -> RemoteTui {
    if let Some(binary) = std::env::var_os("REMUDA_TEST_OVERVIEW_TUI") {
        let mut command = portable_pty::CommandBuilder::new(binary);
        command.args(["--workspace-entry-v1", "cluster", &node.name]);
        command.arg(remuda::daemon::socket_path_in(&node.runtime, &node.name));
        command.args(target);
        command.env("REMUDA_WORKSPACE_CLI", &node.binary);
        command.env("HOME", node.root.join("home"));
        command.env("XDG_CONFIG_HOME", node.root.join("config"));
        command.env("XDG_DATA_HOME", node.root.join("data"));
        command.env("XDG_STATE_HOME", &node.state);
        command.env("REMUDA_RUNTIME_DIR", &node.runtime);
        RemoteTui::spawn(command, 110, 26)
    } else {
        RemoteTui::start_at_size(node, target, 110, 26)
    }
}

#[test]
#[ignore = "requires the real Butler mod in REMUDA_BUTLER_MAIL_TEST_REPO"]
fn chat_overview_preserves_unread_receipts_and_selected_session() {
    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let home = operator_node("chat-home");
    let mut peer = operator_node("chat-peer");
    admit_pair(&home, &peer);
    let listener = Listener::start(&peer);
    point_client_at(&home, &peer, &listener);
    boot_paired_inline_butler(&home, &repo, "sleep 90");
    boot_paired_inline_butler(&peer, &repo, "sleep 90");
    inbox_seed(&home, "HOME_UNREAD", 1, false);
    inbox_seed(&peer, "PEER_READ", 11, true);
    let before = [sqlite_state(&home), sqlite_state(&peer)];
    let peer_id = peer.fingerprint();
    let label = remuda::cluster::membership::addressing::node_label(&peer_id);
    let target = format!("{label}/butler");
    let mut tui = overview_tui(&home, Some(&target));
    let timeout = Duration::from_secs(12);
    tui.wait_for("Remuda >", timeout);
    tui.writer.write_all(b"\x1c").unwrap();
    tui.wait_for("F8 Chat", timeout);
    tui.writer.write_all(b"\x1b[19~").unwrap();
    tui.wait_for("PEER_READ-11", timeout);
    tui.wait_for("HOME_UNREAD-1", timeout);
    tui.writer.write_all(b"\x1b[6~").unwrap();
    wait_for("peer's older page", timeout, || {
        tui.screen_text()
            .lines()
            .any(|line| line.trim_end().ends_with("PEER_READ-1"))
    });
    tui.writer.write_all(b"u").unwrap();
    tui.wait_for("Chat · Unread", timeout);
    assert!(tui.screen_text().contains("HOME_UNREAD-1"));
    assert!(!tui.screen_text().contains("PEER_READ"));
    tui.writer.write_all(b"\x1b").unwrap();
    tui.wait_for("F7 conversation", timeout);
    assert_eq!([sqlite_state(&home), sqlite_state(&peer)], before);
    tui.writer.write_all(b"\x1b[18~").unwrap();
    tui.wait_for(&format!("Conversation · butler · {label}"), timeout);
    tui.writer.write_all(b"\x1b[18~").unwrap();
    peer.stop_daemon();
    tui.writer.write_all(b"\x1b[19~").unwrap();
    tui.wait_for("Partial Inbox results", timeout);
    assert!(tui.screen_text().contains("HOME_UNREAD-1"));
    assert!(tui
        .screen_text()
        .contains(&format!("{label} · unavailable")));
    assert_eq!(sqlite_state(&home), before[0]);
}

#[test]
#[ignore = "requires the real Butler mod in REMUDA_BUTLER_MAIL_TEST_REPO"]
fn browser_thread_history_marks_only_its_origin() {
    use remuda::workspace::inbox::{Inbox, InboxSource, NativeInbox, Reply, Request};
    use remuda_core::workspace::cluster_inbox::{HistoryDirection, WorkspaceInboxOp};
    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let home = operator_node("thread-home");
    let mut peer = operator_node("thread-peer");
    admit_pair(&home, &peer);
    let listener = Listener::start(&peer);
    point_client_at(&home, &peer, &listener);
    boot_paired_inline_butler(&home, &repo, "sleep 90");
    boot_paired_inline_butler(&peer, &repo, "sleep 90");
    inbox_seed(&home, "HOME_COLLISION", 1, false);
    inbox_seed(&peer, "PEER_COLLISION", 2, false);
    let before = [sqlite_state(&home), sqlite_state(&peer)];
    let peer_id = peer.fingerprint();
    let home_id = home.fingerprint();
    let port = NativeInbox::new(&remuda::daemon::socket_path_in(&home.runtime, &home.name));
    let history = WorkspaceInboxOp::History {
        direction: HistoryDirection::Recent,
        only_sources: None,
        cursors: Default::default(),
    };
    let Response::Value(wire) = port.workspace_inbox(&history).unwrap() else {
        panic!("expected authorized workspace history");
    };
    let page = serde_json::from_str::<remuda::workspace::inbox::WorkspaceHistory>(&wire)
        .unwrap()
        .into_page();
    let collision = page
        .messages
        .iter()
        .filter(|m| m.text.ends_with("-1"))
        .collect::<Vec<_>>();
    assert_eq!(collision.len(), 2);
    assert_eq!(collision[0].thread_id, collision[1].thread_id);
    assert_eq!([sqlite_state(&home), sqlite_state(&peer)], before);
    let source = |id: &str| {
        collision
            .iter()
            .find(|row| row.storage_node() == Some(id))
            .unwrap()
            .source
            .as_ref()
            .unwrap()
    };
    let read = |owner: &InboxSource, before_seq| {
        Request::History {
            thread_id: Some(collision[0].thread_id.clone()),
            before_seq,
            after_seq: None,
        }
        .read_at(&port, owner, None)
    };
    let authorize = |ids: &[&str]| {
        write_private_cluster_file(
            &home,
            "operator-inbox.json",
            &serde_json::to_vec(&serde_json::json!({"native_destinations": ids})).unwrap(),
        );
    };
    authorize(&[&home_id]);
    let Err(denied) = read(source(&peer_id), None) else {
        panic!("disallowed source returned a thread");
    };
    assert!(denied.message.contains("denied"), "{}", denied.message);
    assert_eq!([sqlite_state(&home), sqlite_state(&peer)], before);
    authorize(&[&home_id, &peer_id]);
    let Reply::Page(older) =
        read(source(&peer_id), Some(100)).unwrap_or_else(|e| panic!("{}", e.message))
    else {
        panic!("expected an older page");
    };
    assert!(!older.messages[0].is_read);
    assert_eq!([sqlite_state(&home), sqlite_state(&peer)], before);
    peer.stop_daemon();
    assert!(read(source(&peer_id), None).is_err());
    assert_eq!(sqlite_state(&home), before[0]);
    peer.restart_daemon();
    boot_paired_inline_butler(&peer, &repo, "sleep 90");
    assert_eq!([sqlite_state(&home), sqlite_state(&peer)], before);
    open_peer_thread_on_pty(&home, &peer, &before);
    assert_eq!(sqlite_state(&home), before[0]);
    let decode = |value: &str| serde_json::from_str::<serde_json::Value>(value).unwrap();
    let peer_before = decode(&before[1]);
    let mut peer_after = decode(&sqlite_state(&peer));
    assert_eq!(peer_after["rows"][0]["is_read"], 1);
    peer_after["rows"][0]["is_read"] = 0.into();
    assert_eq!(peer_after, peer_before, "only the opened row may change");
}

fn open_peer_thread_on_pty(home: &Node, peer: &Node, before: &[String; 2]) {
    let label = remuda::cluster::membership::addressing::node_label(&peer.fingerprint());
    let mut tui = overview_tui(home, Some(&format!("{label}/butler")));
    let timeout = Duration::from_secs(10);
    tui.wait_for("Remuda >", timeout);
    tui.writer.write_all(b"\x1c").unwrap();
    tui.wait_for("F8 Chat", timeout);
    tui.writer.write_all(b"\x1b[19~").unwrap();
    tui.wait_for("HOME_COLLISION-1", timeout);
    tui.wait_for("PEER_COLLISION-1", timeout);
    tui.writer.write_all(b"u").unwrap();
    tui.wait_for("Chat · Unread", timeout);
    let screen = tui.screen_text();
    let down = screen
        .lines()
        .position(|line| line.contains("PEER_COLLISION-1"))
        .unwrap()
        - screen
            .lines()
            .position(|line| line.starts_with('›'))
            .unwrap();
    for _ in 0..down {
        tui.writer.write_all(b"\x1b[B").unwrap();
    }
    wait_for("explicit peer row selection", timeout, || {
        tui.screen_text()
            .lines()
            .any(|line| line.starts_with('›') && line.contains("PEER_COLLISION-1"))
    });
    assert_eq!([sqlite_state(home), sqlite_state(peer)], *before);
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for(&format!("Thread · {label}"), timeout);
    tui.wait_for("PEER_COLLISION-1", timeout);
    assert!(!tui.screen_text().contains("HOME_COLLISION-1"));
    tui.writer.write_all(b"\x1b").unwrap();
    tui.wait_for("Chat · Unread", timeout);
    assert!(tui.screen_text().contains("HOME_COLLISION-1"));
    assert!(!tui.screen_text().contains("PEER_COLLISION-1"));
}

#[test]
#[ignore = "requires the real Butler mod in REMUDA_BUTLER_MAIL_TEST_REPO"]
fn older_chat_pages_retry_the_same_origin_without_marking_read() {
    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let home = operator_node("older-home");
    let mut peer = operator_node("older-peer");
    admit_pair(&home, &peer);
    let listener = Listener::start(&peer);
    point_client_at(&home, &peer, &listener);
    boot_paired_inline_butler(&home, &repo, "sleep 90");
    boot_paired_inline_butler(&peer, &repo, "sleep 90");
    seed_mail(&home, "HOME_COLLISION", 22, false, true);
    seed_mail(&peer, "PEER_THREAD", 22, false, true);
    let label = remuda::cluster::membership::addressing::node_label(&peer.fingerprint());
    let mut tui = overview_tui(&home, Some(&format!("{label}/butler")));
    let timeout = Duration::from_secs(12);
    tui.wait_for("Remuda >", timeout);
    tui.writer.write_all(b"\x1c").unwrap();
    tui.wait_for("F8 Chat", timeout);
    tui.writer.write_all(b"\x1b[19~").unwrap();
    tui.wait_for("PEER_THREAD-1", timeout);
    let peer_selected = |tui: &RemoteTui| {
        tui.screen_text()
            .lines()
            .any(|line| line.starts_with('›') && line.trim_end().ends_with("PEER_THREAD-1"))
    };
    if !peer_selected(&tui) {
        tui.writer.write_all(b"\x1b[B").unwrap();
    }
    wait_for("selected peer thread", timeout, || peer_selected(&tui));
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for(&format!("Thread · {label}"), timeout);
    tui.wait_for("PEER_THREAD-20", timeout);
    tui.wait_for("PgUp older", timeout);
    // Keep an unread oldest row after the intentional read on explicit open.
    // This makes an accidental repeat of recent History observable in SQLite.
    eval_node(
        &peer,
        r#"
      local db = assert(remuda._butler_simple_inbox).db
      assert(db:exec("UPDATE simple_inbox SET is_read = 0 WHERE message_id = '01ARZ3NDEKTSV4RRFFQ69G5F01'"))
      return "seeded unread oldest row"
    "#,
    );
    let before = [sqlite_state(&home), sqlite_state(&peer)];
    tui.writer.write_all(b"\x1b[5~").unwrap();
    wait_for("first older page", timeout, || {
        tui.screen_text().contains("PgUp older") && {
            tui.writer.write_all(b"\x1b[A").unwrap();
            tui.screen_text()
                .lines()
                .any(|line| line.trim_end() == "PEER_THREAD-3")
        }
    });
    assert_eq!([sqlite_state(&home), sqlite_state(&peer)], before);

    peer.stop_daemon();
    tui.writer.write_all(b"\x1b[5~").unwrap();
    tui.wait_for("PgUp retry", timeout);
    assert!(tui
        .screen_text()
        .lines()
        .any(|line| line.trim_end() == "PEER_THREAD-3"));
    assert_eq!(sqlite_state(&home), before[0]);
    peer.restart_daemon();
    boot_paired_inline_butler(&peer, &repo, "sleep 90");
    assert_eq!(sqlite_state(&peer), before[1]);
    tui.writer.write_all(b"\x1b[5~").unwrap();
    wait_for("oldest message after retry", timeout, || {
        tui.writer.write_all(b"\x1b[A").unwrap();
        tui.screen_text()
            .lines()
            .any(|line| line.trim_end() == "PEER_THREAD-1")
    });
    let screen = tui.screen_text();
    assert_eq!(
        screen
            .lines()
            .filter(|line| line.trim_end() == "PEER_THREAD-3")
            .count(),
        1
    );
    assert!(!screen.contains("HOME_COLLISION"));
    assert!(!screen.contains("PgUp"));
    assert_eq!([sqlite_state(&home), sqlite_state(&peer)], before);
    tui.writer.write_all(b"\x1b").unwrap();
    tui.wait_for("Chat · All conversations", timeout);
    assert!(peer_selected(&tui));
    assert_eq!([sqlite_state(&home), sqlite_state(&peer)], before);
}

const GUARDED_GROUP_ROOT: &str = "01ARZ3NDEKTSV4RRFFQ69G5F01";

fn seed_group_reply(peer: &Node, invitee: &Node) {
    let remote = eval_node(
        invitee,
        r#"
      local member=assert(remuda._butler_bus.agents.butler)
      local peer=assert(remuda._butler_group_peer)
      local actor=remuda._butler_operator_inbox.selected_member(
        {session=member.session_name,instance_id=member.instance_id})
      return remuda.json.encode(peer.wire_address(actor,peer.cluster_nodes()))
    "#,
    );
    eval_node(
        peer,
        &format!(
            r#"
      local cfg=assert(remuda._butler_managed_threads_config)
      local store,db=cfg.simple.store,cfg.simple.db
      local wire=remuda.json.decode({remote:?})
      local self=cfg.peer.cluster_nodes()
      local owner=remuda._butler_operator_inbox.configured_owner()
      local agent=assert(remuda._butler_bus.agents.butler)
      local active=remuda._butler_operator_inbox.selected_member({{session=agent.session_name,instance_id=agent.instance_id}})
      local root={GUARDED_GROUP_ROOT:?}
      local removed={{host='local', kind='session', id=cfg.mail.new_message_id(),
        session='historical-recipient', alias='historical-recipient', instance_id='retired'}}
      local scope=self..'/'..root
      assert(cfg.mail.queue_logical(owner,{{{{address=active,role='to',deliver=false}},
        {{address=removed,role='to',deliver=false}}}},'PEER_MANAGED_GROUP',
        {{id=root,subject='Managed group',thread_scope=scope,thread_view=root}}))
      local state=cfg.membership.new(cfg.peer.wire_address(owner,self),
        {{cfg.peer.wire_address(active,self),wire}})
      local pin=state.members[3].address
      remuda._qa_group_invitation=cfg.mail.new_message_id()
      state.members[3].pending=remuda._qa_group_invitation
      -- The ACK is injected after the user reviews. Reply delivery uses real TCP.
      remuda._qa_group_ack={{node=pin.node, recipients={{{{session=pin.session,instance_id=pin.instance_id,
        status='accepted',recipient_id=pin.id}}}}}}
      pin.id=nil
      remuda._qa_group_removed=removed.id
      assert(cfg.mail.queue_logical(owner,{{{{address=cfg.peer.local_address(pin,self),role='to',deliver=false}}}},
        'PENDING_INVITATION',{{id=remuda._qa_group_invitation,subject='Invite',
          thread_scope=scope,thread_view=root,jobs={{{{node=pin.node,payload='fixture'}}}},
          thread_head={{scope=scope,previous_revision=0,state=remuda.json.encode(state)}}}}))
      assert(db:exec('UPDATE peer_group_outbox SET next_attempt=9999999999 WHERE message_id=?',
        {{remuda._qa_group_invitation}}))
      local hook=remuda._butler_paired_inbox
      remuda._qa_group_submissions=0
      remuda._butler_paired_inbox=function(request,...)
        local result=hook(request,...)
        if request.kind=='guarded_group_reply' and request.action.mode=='submit' then
          remuda._qa_group_submissions=remuda._qa_group_submissions+1
          if result.group=='confirmed' then error('simulated loss of response after commit',0) end
        end
        return result
      end
    "#
        ),
    );
}

#[test]
#[ignore = "requires real Butler mod in REMUDA_BUTLER_MAIL_TEST_REPO"]
fn guarded_group_reply_requires_source_and_current_native_grant() {
    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let home = operator_node("group-grant-home");
    let peer = operator_node("group-grant-peer");
    admit_pair(&home, &peer);
    let listener = Listener::start(&peer);
    point_client_at(&home, &peer, &listener);
    boot_paired_inline_butler(&home, &repo, "sleep 120");
    boot_paired_inline_butler(&peer, &repo, "sleep 120");
    seed_group_reply(&peer, &home);
    assert_group_reply_rechecks_grant(&peer, &home);
}

fn assert_group_reply_rechecks_grant(peer: &Node, home: &Node) {
    use remuda::workspace::inbox::{Inbox, NativeInbox};
    use remuda_core::workspace::{
        cluster_inbox::WorkspaceInboxOp,
        inbox::{GroupReplyAction, GroupReplyTarget, InboxOp},
    };
    let source = peer.fingerprint();
    let target = GroupReplyTarget {
        source: source.clone(),
        operator_id: INBOX_TEST_OWNER.into(),
        thread_id: GUARDED_GROUP_ROOT.into(),
        message_id: GUARDED_GROUP_ROOT.into(),
    };
    let port = NativeInbox::new(&remuda::daemon::socket_path_in(&home.runtime, &home.name));
    let invoke = |call_source, action, id: Option<&str>| {
        port.workspace_inbox(&WorkspaceInboxOp::Scoped {
            source: Some(call_source),
            operation: InboxOp::GuardedGroupReply {
                target: target.clone(),
                action,
            },
            request_id: id.map(str::to_owned),
        })
        .unwrap()
    };
    let Response::Value(prepared) = invoke(source.clone(), GroupReplyAction::Prepare, None) else {
        panic!("approved source did not prepare");
    };
    let audience = serde_json::from_str::<serde_json::Value>(&prepared).unwrap()["value"]
        ["audience"]
        .as_str()
        .unwrap()
        .to_owned();
    let before = sqlite_state(peer);
    assert!(matches!(
        invoke(home.fingerprint(), GroupReplyAction::Prepare, None),
        Response::Error(_)
    ));
    let revoked = peer
        .command()
        .args(["cluster", "inbox", "revoke", &home.fingerprint()])
        .output()
        .unwrap();
    assert!(revoked.status.success(), "{revoked:?}");
    let response = invoke(
        source,
        GroupReplyAction::Submit {
            text: "POST_REVOKE".into(),
            audience,
        },
        Some("after-revoke"),
    );
    if let Response::Value(value) = response {
        let result: serde_json::Value = serde_json::from_str(&value).unwrap();
        assert_ne!(result["value"]["group"], "confirmed");
    }
    assert_eq!(sqlite_state(peer), before);
}
#[test]
#[ignore = "requires real Butler mod in REMUDA_BUTLER_MAIL_TEST_REPO"]
fn f8_group_reply_all_reviews_current_audience_and_confirms_without_resending() {
    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let home = operator_node("group-reply-home");
    let peer = operator_node("group-reply-peer");
    admit_pair(&home, &peer);
    let peer_listener = Listener::start(&peer);
    let home_listener = Listener::start(&home);
    point_client_at(&home, &peer, &peer_listener);
    point_client_at(&peer, &home, &home_listener);
    boot_paired_inline_butler(&home, &repo, "sleep 120");
    boot_paired_inline_butler(&peer, &repo, "sleep 120");
    inbox_seed(&home, "HOME_COLLISION", 1, false);
    seed_group_reply(&peer, &home);
    let peer_id = peer.fingerprint();
    let label = remuda::cluster::membership::addressing::node_label(&peer_id);
    let timeout = Duration::from_secs(15);
    let mut tui = overview_tui(&home, Some(&format!("{label}/butler")));
    tui.wait_for("Remuda >", timeout);
    tui.writer.write_all(b"\x1c\x1b[19~").unwrap();
    tui.wait_for("PEER_MANAGED_GROUP", timeout);
    tui.wait_for("HOME_COLLISION", timeout);
    let screen = tui.screen_text();
    let rows = screen.lines().collect::<Vec<_>>();
    let selected = rows.iter().position(|line| line.starts_with('›')).unwrap();
    let target = rows
        .iter()
        .position(|line| line.contains("PEER_MANAGED_GROUP"))
        .unwrap();
    let key: &[u8] = if selected < target {
        b"\x1b[B"
    } else {
        b"\x1b[A"
    };
    for _ in 0..selected.abs_diff(target) {
        tui.writer.write_all(key).unwrap();
    }
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for(&format!("Thread · {label}"), timeout);
    tui.wait_for("r reply all", timeout);
    tui.writer.write_all(b"r").unwrap();
    tui.wait_for("Reply All to 1 recipient", timeout);
    assert!(!tui.screen_text().contains("historical-recipient"));
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for("Reply All to reviewed recipients", timeout);
    eval_node(
        &peer,
        r#"
      local cfg=remuda._butler_managed_threads_config
      local ack=remuda._qa_group_ack
      local store,db=cfg.simple.store,cfg.simple.db
      assert(store.finish_peer_group(db,remuda._qa_group_invitation,ack.node,remuda.json.encode(ack)))
      assert(assert(store.managed_thread(db,cfg.peer.cluster_nodes()..'/01ARZ3NDEKTSV4RRFFQ69G5F01')).revision==1)
    "#,
    );
    tui.writer.write_all(b"reviewed group reply\r").unwrap();
    tui.wait_for("Audience changed", timeout);
    assert!(tui.screen_text().contains("reviewed group reply"));
    tui.writer.write_all(b"r").unwrap();
    tui.wait_for("Reply All to 2 recipients", timeout);
    assert!(tui.screen_text().contains(&home.fingerprint()));
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for("Reply All to reviewed recipients", timeout);
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for("Reply unconfirmed", timeout);
    tui.writer.write_all(b"\rc").unwrap();
    tui.wait_for("Reply saved to Inbox", timeout);
    assert_group_reply_delivery(&peer, &home, timeout);
}

fn assert_group_reply_delivery(peer: &Node, home: &Node, timeout: Duration) {
    let delivery = eval_node(
        peer,
        r#"
      local cfg=remuda._butler_managed_threads_config
      local db=cfg.simple.db
      local rows=assert(db:query('SELECT message_id FROM simple_messages WHERE body=?',{'reviewed group reply'}))
      assert(#rows==1 and remuda._qa_group_submissions==2)
      local id=rows[1].message_id
      local active=assert(remuda._butler_bus.agents.butler)
      assert(cfg.mail.operator_message(active.id,id) and not cfg.mail.operator_message(remuda._qa_group_removed,id))
      assert(assert(db:query('SELECT count(*) AS n FROM operator_requests'))[1].n==1)
      assert(assert(db:query('SELECT count(*) AS n FROM peer_thread_command_outbox'))[1].n==0)
      assert(#assert(cfg.simple.store.peer_group_outcomes(db,id))==1)
      return id
    "#,
    );
    wait_for("one real remote recipient", timeout, || {
        eval_node(
            home,
            &format!(
                r#"
          local agent=assert(remuda._butler_bus.agents.butler)
          local row=remuda._butler_mail.operator_message(agent.id,{delivery:?})
          if not row then return 'waiting' end
          assert(row.body=='reviewed group reply')
          local db=remuda._butler_simple_inbox.db
          assert(assert(db:query('SELECT count(*) AS n FROM simple_messages WHERE body=?',{{row.body}}))[1].n==1)
          assert(remuda._butler_mail.operator_message({INBOX_TEST_OWNER:?},{GUARDED_GROUP_ROOT:?}).body=='HOME_COLLISION-1')
          return 'delivered'
        "#
            ),
        ) == "delivered"
    });
}

#[test]
#[ignore = "requires real Butler mod in REMUDA_BUTLER_MAIL_TEST_REPO"]
fn f8_forward_confirms_only_the_exact_source_after_response_loss() {
    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let home = operator_node("forward-home");
    let peer = operator_node("forward-peer");
    admit_pair(&home, &peer);
    let peer_listener = Listener::start(&peer);
    let home_listener = Listener::start(&home);
    point_client_at(&home, &peer, &peer_listener);
    point_client_at(&peer, &home, &home_listener);
    boot_paired_inline_butler(&home, &repo, "sleep 120");
    boot_paired_inline_butler(&peer, &repo, "sleep 120");
    inbox_seed(&home, "HOME_COLLISION", 1, false);
    inbox_seed(&peer, "PEER_FORWARD_ORIGINAL", 1, false);
    eval_node(
        &peer,
        r#"
        local run = remuda._butler_paired_inbox
        remuda._qa_forward_calls = 0
        remuda._butler_paired_inbox = function(request, ...)
          local receipt = run(request, ...)
          if request.kind == 'scoped_forward' and request.action.mode == 'submit' then
            remuda._qa_forward_calls = remuda._qa_forward_calls + 1
            assert(receipt.message_id)
            error('fixture lost successful Forward response')
          end
          return receipt
        end
        remuda._qa_forward_transport = remuda.cluster._peer_inbox_start
        remuda.cluster._peer_inbox_start = function() return nil end
        "#,
    );
    let peer_id = peer.fingerprint();
    let label = remuda::cluster::membership::addressing::node_label(&peer_id);
    let timeout = Duration::from_secs(15);
    let mut tui = overview_tui(&home, Some(&format!("{label}/butler")));
    tui.wait_for("Remuda >", timeout);
    tui.writer.write_all(b"\x1c\x1b[19~").unwrap();
    tui.wait_for("HOME_COLLISION", timeout);
    tui.wait_for("PEER_FORWARD_ORIGINAL", timeout);
    tui_select(&mut tui, "PEER_FORWARD_ORIGINAL");
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for("f forward", timeout);
    let before = sqlite_state(&peer);
    tui.writer.write_all(b"f\r\x1b").unwrap();
    tui.wait_for("f forward", timeout);
    assert_eq!(sqlite_state(&peer), before);
    tui.writer.write_all(b"f\r").unwrap();
    let home_label = remuda::cluster::membership::addressing::node_label(&home.fingerprint());
    tui.wait_for(&home_label, timeout);
    tui.wait_for(&label, timeout);
    tui_select(&mut tui, &home_label);
    tui.writer.write_all(b"t").unwrap();
    tui.wait_for(&format!("To  butler · {home_label}"), timeout);
    tui_select(&mut tui, &label);
    tui.writer.write_all(b"c\r").unwrap();
    tui.wait_for("Optional note", timeout);
    tui.writer.write_all(b"Forward evidence\r").unwrap();
    tui.wait_for("Forward unconfirmed", timeout);
    tui.writer.write_all(b"\rc").unwrap();
    tui.wait_for("Forward saved · remote delivery queued", timeout);

    let id = inspect_forward(&peer, &home.fingerprint());
    eval_node(
        &peer,
        "remuda.cluster._peer_inbox_start = remuda._qa_forward_transport",
    );
    wait_for(
        "mail reaches the actual remote To recipient",
        timeout,
        || {
            let received = eval_node(
                &home,
                &format!(
                    r#"
            local agent = assert(remuda._butler_bus.agents.butler)
            local mail = remuda._butler_mail
            local row = mail.operator_message(agent.id, {id:?})
            assert(mail.operator_message({INBOX_TEST_OWNER:?},{GUARDED_GROUP_ROOT:?}).body == 'HOME_COLLISION-1')
            if not row then return 'waiting' end
            assert(row.body == 'Forward evidence\n\nPEER_FORWARD_ORIGINAL-1')
            return 'received'
            "#
                ),
            );
            received == "received"
        },
    );
    wait_for(
        "source observes remote recipient acknowledgement",
        timeout,
        || {
            eval_node(&peer, &format!(
            "local _, status = next(remuda._butler_group_peer.delivery_states({id:?})[{:?}]); return status or 'queued'",
            home.fingerprint(),
        )) == "accepted"
        },
    );
}

fn tui_select(tui: &mut RemoteTui, label: &str) {
    let screen = tui.screen_text();
    let lines = screen.lines().collect::<Vec<_>>();
    let selected = lines.iter().position(|line| line.starts_with('›')).unwrap();
    let target = lines
        .iter()
        .position(|line| line.contains(label) && (line.starts_with(' ') || line.starts_with('›')))
        .unwrap();
    let key: &[u8] = if selected < target {
        b"\x1b[B"
    } else {
        b"\x1b[A"
    };
    for _ in 0..selected.abs_diff(target) {
        tui.writer.write_all(key).unwrap();
    }
}

fn inspect_forward(peer: &Node, home: &str) -> String {
    eval_node(
        peer,
        &format!(
            r#"
        local cfg = remuda._butler_operator_mail_config
        local mail, db = cfg.mail, cfg.simple.db
        local owner, original = {INBOX_TEST_OWNER:?}, {GUARDED_GROUP_ROOT:?}
        local body = 'Forward evidence\n\nPEER_FORWARD_ORIGINAL-1'
        local rows = assert(db:query('SELECT message_id FROM simple_messages WHERE body=?', {{body}}))
        assert(#rows == 1 and remuda._qa_forward_calls == 1)
        local id = rows[1].message_id
        local envelope = remuda.json.decode(assert(mail.operator_message(owner, id)).envelope)
        assert(envelope.forward_of == original and not envelope.in_reply_to)
        assert(#envelope.to == 1 and envelope.to[1].host == 'cluster:' .. {home:?})
        assert(#envelope.cc == 1 and envelope.cc[1].host == 'local')
        assert(mail.operator_message(remuda._butler_bus.agents.butler.id, id).body == body)
        assert(mail.operator_message(owner, original).body == 'PEER_FORWARD_ORIGINAL-1')
        assert(assert(db:query('SELECT count(*) AS n FROM operator_requests'))[1].n == 1)
        local jobs = cfg.simple.store.peer_group_outcomes(db, id)
        assert(#jobs == 1 and not jobs[1].ack)
        return id
        "#
        ),
    )
}

#[test]
#[ignore = "requires the real Butler mod in REMUDA_BUTLER_MAIL_TEST_REPO"]
fn selected_guarded_group_reply_has_one_recipient_and_read_only_confirmation() {
    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let home = operator_node("selected-group-home");
    let peer = operator_node("selected-group-peer");
    admit_pair(&home, &peer);
    point_client_at(&home, &peer, &Listener::start(&peer));
    point_client_at(&peer, &home, &Listener::start(&home));
    boot_paired_inline_butler(&home, &repo, "sleep 120");
    boot_paired_inline_butler(&peer, &repo, "sleep 120");
    seed_group_reply(&home, &peer);
    let before = sqlite_state(&home);
    let result = eval_node(
        &home,
        &format!(
            r#"
        local cfg=assert(remuda._butler_managed_threads_config)
        local store,db=cfg.simple.store,cfg.simple.db
        local authority=cfg.peer.cluster_nodes()
        local owner=remuda._butler_operator_inbox.configured_owner()
        local agent=assert(remuda._butler_bus.agents.butler)
        local target={{source=authority,operator_id=owner.id,thread_id={GUARDED_GROUP_ROOT:?},message_id={GUARDED_GROUP_ROOT:?}}}
        local recipient={{session=agent.session_name,instance_id=agent.instance_id,role="to"}}
        local selected=assert(remuda._butler_managed_threads).guarded_reply
        local ready=selected(owner,target,{{mode="prepare_selected",recipient=recipient}})
        assert(ready.selected_group=="ready", remuda.json.encode(ready))
        assert(#remuda.json.decode(ready.audience)[3]==1)
        local ack=remuda._qa_group_ack
        assert(store.finish_peer_group(db,remuda._qa_group_invitation,ack.node,remuda.json.encode(ack)))
        local remote={{session=ack.recipients[1].session,instance_id=ack.recipients[1].instance_id,node=ack.node,role="to"}}
        local other=selected(owner,target,{{mode="prepare_selected",recipient=remote}})
        assert(other.selected_group=="ready" and other.audience~=ready.audience)
        local switched=selected(owner,target,{{mode="submit_selected",recipient=remote,
          audience=ready.audience,text="selected group reply"}},"wrong-audience")
        assert(switched.selected_group=="stale", remuda.json.encode(switched))
        local removed={{session="historical-recipient",instance_id="retired",role="to"}}
        assert(selected(owner,target,{{mode="prepare_selected",recipient=removed}}).selected_group=="read_only")
        local bad_target={{source=ack.node,operator_id=owner.id,thread_id=target.thread_id,message_id=target.message_id}}
        assert(selected(owner,bad_target,{{mode="prepare_selected",recipient=recipient}}).selected_group=="read_only")
        local before=assert(db:query("SELECT count(*) AS count FROM simple_inbox"))[1].count
        local action={{mode="confirm_selected",recipient=recipient,audience=ready.audience,text="selected group reply"}}
        assert(selected(owner,target,action,"selected-id").selected_group=="unconfirmed")
        assert(assert(db:query("SELECT count(*) AS count FROM simple_inbox"))[1].count==before)
        action.mode="submit_selected"
        local stored=selected(owner,target,action,"selected-id")
        assert(stored.selected_group=="confirmed",remuda.json.encode(stored))
        assert(selected(owner,target,action,"selected-id").message_id==stored.message_id)
        action.mode="confirm_selected"
        assert(selected(owner,target,action,"selected-id").message_id==stored.message_id)
        local all=selected(owner,target,{{mode="prepare"}})
        assert(all.group=="ready")
        assert(selected(owner,target,{{mode="confirm",audience=all.audience,text=action.text}},
          "selected-id").group=="unconfirmed")
        action.recipient=remote
        assert(selected(owner,target,action,"selected-id").selected_group=="unconfirmed")
        action.recipient=recipient
        action.text="another body"
        assert(selected(owner,target,action,"selected-id").selected_group=="unconfirmed")
        local rows=assert(db:query("SELECT envelope,delivery FROM readable_inbox WHERE message_id=?",{{stored.message_id}}))
        assert(#rows==2)
        for _, row in ipairs(rows) do
          local sent=remuda.json.decode(row.envelope)
          assert(sent.in_reply_to==target.message_id and #sent.to==1 and #(sent.cc or {{}})==0)
          assert(sent.to[1].instance_id==recipient.instance_id)
        end
        assert(assert(db:query("SELECT count(*) AS count FROM peer_group_outbox WHERE message_id=?",{{stored.message_id}}))[1].count==0)
        local subset={{mode="selected_subset",recipients={{recipient,remote}},intent={{mode="prepare"}}}}
        local preview=selected(owner,target,subset)
        assert(preview.selected_group=="ready" and #remuda.json.decode(preview.audience)[3]==2)
        subset.intent={{mode="submit",audience=ready.audience,text="subset reply"}}
        assert(selected(owner,target,subset,"subset-id").selected_group=="stale")
        subset.intent.audience=preview.audience
        local saved=selected(owner,target,subset,"subset-id")
        assert(saved.selected_group=="confirmed",remuda.json.encode(saved))
        assert(selected(owner,target,subset,"subset-id").message_id==saved.message_id)
        subset.intent.mode="confirm"
        assert(selected(owner,target,subset,"subset-id").message_id==saved.message_id)
        subset.recipients[2]=removed
        assert(selected(owner,target,subset,"subset-id").selected_group=="unconfirmed")
        subset.intent={{mode="prepare"}}
        assert(selected(owner,target,subset).selected_group=="read_only")
        assert(assert(db:query("SELECT count(*) AS count FROM peer_group_outbox WHERE message_id=?",{{saved.message_id}}))[1].count==1)
        assert(assert(store.managed_thread(db, authority.."/"..target.thread_id)).revision==1)
        return 'exact'
    "#
        ),
    );
    assert_eq!(result, "exact");
    let after = sqlite_state(&home);
    let before: serde_json::Value = serde_json::from_str(&before).unwrap();
    let after: serde_json::Value = serde_json::from_str(&after).unwrap();
    assert_eq!(before["receipts"], after["receipts"]);
    for row in before["rows"].as_array().unwrap() {
        assert!(after["rows"].as_array().unwrap().contains(row));
    }
}

#[test]
#[ignore = "requires the real Butler mod in REMUDA_BUTLER_MAIL_TEST_REPO"]
fn guarded_removal_confirms_the_exact_request_after_response_loss() {
    use remuda::workspace::inbox::{GroupRemoval, NativeInbox, RemovalOutcome};
    use remuda_core::workspace::inbox::{
        GroupRecipient, GroupReplyTarget, RecipientRole, ThreadRemovalIntent,
    };

    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let authority = operator_node("guarded-remove-origin");
    let peer = operator_node("guarded-remove-peer");
    admit_pair(&authority, &peer);
    point_client_at(&authority, &peer, &Listener::start(&peer));
    point_client_at(&peer, &authority, &Listener::start(&authority));
    boot_paired_inline_butler(&authority, &repo, "sleep 120");
    boot_paired_inline_butler(&peer, &repo, "sleep 120");
    seed_group_reply(&authority, &peer);
    let target = GroupReplyTarget {
        source: authority.fingerprint(),
        operator_id: INBOX_TEST_OWNER.into(),
        thread_id: GUARDED_GROUP_ROOT.into(),
        message_id: GUARDED_GROUP_ROOT.into(),
    };
    let peer_instance = eval_node(
        &peer,
        "return assert(remuda._butler_bus.agents.butler).instance_id",
    );
    let intent = ThreadRemovalIntent {
        revision: 1,
        pending: true,
        recipient: GroupRecipient {
            role: RecipientRole::To,
            session: "butler".into(),
            node: Some(peer.fingerprint()),
            instance_id: peer_instance,
        },
    };
    let reviewed = GroupRemoval::review(target.clone(), intent.clone()).unwrap();
    let socket = remuda::daemon::socket_path_in(&authority.runtime, &authority.name);
    let native = NativeInbox::new(&socket);
    assert!(matches!(
        reviewed.confirm(&native),
        RemovalOutcome::Unconfirmed
    ));
    let before = sqlite_state(&authority);
    eval_node(
        &authority,
        r#"
        local cfg=remuda._butler_managed_threads_config
        local ack=remuda._qa_group_ack
        assert(cfg.simple.store.finish_peer_group(cfg.simple.db,remuda._qa_group_invitation,
          ack.node,remuda.json.encode(ack)))
        return 'active'
        "#,
    );
    assert!(matches!(reviewed.submit(&native), RemovalOutcome::Stale));

    let active_intent = ThreadRemovalIntent {
        pending: false,
        ..intent
    };
    let exact = GroupRemoval::review(target.clone(), active_intent.clone()).unwrap();
    eval_node(
        &authority,
        r#"
        local hook=remuda._butler_paired_inbox
        remuda._qa_remove_submits=0
        remuda._butler_paired_inbox=function(request,...)
          local result=hook(request,...)
          if request.kind=='guarded_thread_remove' and request.action.mode=='submit' then
            remuda._qa_remove_submits=remuda._qa_remove_submits+1
            if result.removal=='committed' then error('isolated lost removal response',0) end
          end
          return result
        end
        return 'ok'
        "#,
    );
    assert!(matches!(exact.submit(&native), RemovalOutcome::Unconfirmed));
    assert!(matches!(
        exact.confirm(&NativeInbox::new(&socket)),
        RemovalOutcome::Committed { revision: 2 }
    ));
    let unrelated = GroupRemoval::review(target, active_intent).unwrap();
    assert!(matches!(
        unrelated.confirm(&native),
        RemovalOutcome::Unconfirmed
    ));
    assert_eq!(sqlite_state(&authority), before);
    assert_eq!(
        eval_node(&authority, "return tostring(remuda._qa_remove_submits)"),
        "1"
    );
    assert_removed_from_roster(&authority, &peer, &native);
}

fn assert_removed_from_roster(
    authority: &Node,
    peer: &Node,
    native: &remuda::workspace::inbox::NativeInbox,
) {
    use remuda::workspace::inbox::InboxSource;
    use remuda_core::workspace::inbox::InboxOp;

    let source = InboxSource::local(authority.fingerprint());
    let removed = remuda::workspace::inbox::Request::Group(InboxOp::ThreadRoster {
        message_id: GUARDED_GROUP_ROOT.into(),
    })
    .read_at(native, &source, None)
    .unwrap_or_else(|error| panic!("{}", error.message));
    let remuda::workspace::inbox::Reply::ThreadRoster(roster) = removed else {
        panic!("expected exact roster");
    };
    assert_eq!(roster.revision, 2);
    assert!(roster
        .members
        .iter()
        .all(|member| member.node != Some(peer.fingerprint())));
}

#[test]
#[ignore = "one isolated unclustered Node with real Butler"]
fn shared_new_chat_uses_one_default_source_on_a_standalone_node() {
    use remuda::workspace::inbox::{NativeInbox, Reply, Request as MailRequest};
    use remuda_core::workspace::{
        cluster_inbox::STANDALONE_INBOX,
        inbox::{GroupRecipient, InboxOp, RecipientRole},
    };
    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let standalone = Node::start_fixture(
        "one-inbox-new-chat",
        PathBuf::from(env!("CARGO_BIN_EXE_remuda")),
        vec![(
            "REMUDA_BUTLER_OPERATOR_MAILBOX_ID".into(),
            INBOX_TEST_OWNER.into(),
        )],
        None,
        false,
    );
    let instance = boot_group_butler(&standalone, &repo);
    let request = MailRequest::Group(InboxOp::SendMany {
        subject: None,
        recipients: vec![GroupRecipient {
            node: None,
            session: "butler".into(),
            instance_id: instance,
            role: RecipientRole::To,
        }],
        text: "A new chat on one source".into(),
    });
    let native = NativeInbox::new(&remuda::daemon::socket_path_in(
        &standalone.runtime,
        &standalone.name,
    ));
    let prepared = request
        .prepare_chat(&native)
        .unwrap_or_else(|error| panic!("{}", error.message));
    assert_eq!(prepared.source().destination(), STANDALONE_INBOX);
    let Reply::Sent { message_id, queued } = prepared
        .execute(&native)
        .unwrap_or_else(|error| panic!("{}", error.message))
    else {
        panic!("expected committed root")
    };
    assert!(!queued && group_butler_row(&standalone, &message_id).is_object());
    println!(
        "The same New Chat preparation used the standalone default mailbox as a single source"
    );
}

#[test]
#[ignore = "requires two isolated Nodes and the real Butler mod"]
fn guarded_topic_and_new_chat_reconcile_only_the_exact_root() {
    use remuda::workspace::inbox::{InboxSource, NativeInbox, Reply, Request, TopicRoster};
    use remuda_core::workspace::inbox::{GroupRecipient, InboxOp};

    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let home = operator_node("compose-home");
    let origin = operator_node("compose-origin");
    admit_pair(&home, &origin);
    point_client_at(&home, &origin, &Listener::start(&origin));
    point_client_at(&origin, &home, &Listener::start(&home));
    boot_paired_inline_butler(&home, &repo, "sleep 120");
    boot_paired_inline_butler(&origin, &repo, "sleep 120");
    inbox_seed(&home, "COLLIDING_PARENT", 1, false);
    seed_group_reply(&origin, &home);
    let before = [sqlite_state(&home), sqlite_state(&origin)];
    let native = || NativeInbox::new(&remuda::daemon::socket_path_in(&home.runtime, &home.name));
    let inbox = native();
    let source = InboxSource::local(origin.fingerprint());
    let read_roster = || {
        let request = Request::Group(InboxOp::ThreadRoster {
            message_id: GUARDED_GROUP_ROOT.into(),
        });
        match request
            .read_at(&inbox, &source, None)
            .unwrap_or_else(|e| panic!("{}", e.message))
        {
            Reply::ThreadRoster(roster) => TopicRoster {
                parent_id: GUARDED_GROUP_ROOT.into(),
                revision: roster.revision,
                active: roster.active_group_recipients(source.destination()),
            },
            _ => panic!("expected the remote source roster"),
        }
    };
    let request = |subject: &str, body: &str, recipients: Vec<GroupRecipient>| {
        Request::Group(InboxOp::SendMany {
            subject: Some(subject.into()),
            text: body.into(),
            recipients,
        })
    };
    let topic = |roster: TopicRoster| {
        request("Exact topic", "Independent root", roster.active.clone())
            .scoped(source.clone(), None)
            .unwrap_or_else(|e| panic!("{}", e.message))
            .prepare_composition(&inbox, Some(roster))
            .unwrap_or_else(|e| panic!("{}", e.message))
    };
    let initial = read_roster();
    assert_eq!(initial.active.len(), 1);
    let stale = topic(initial.clone());
    assert_eq!([sqlite_state(&home), sqlite_state(&origin)], before);
    activate_topic_member_and_lose_response(&origin);
    let after_accept = read_roster();
    assert_eq!(initial.revision, after_accept.revision);
    assert_eq!(after_accept.active.len(), 2);
    let error = stale
        .submit_composition(&inbox)
        .err()
        .expect("same revision alone cannot approve");
    assert!(!error.uncertain && error.message.contains("participants changed"));
    assert_eq!([sqlite_state(&home), sqlite_state(&origin)], before);
    let exact = topic(after_accept.clone());
    assert!(exact.confirm_composition(&inbox).is_err());
    assert!(exact.submit_composition(&inbox).err().unwrap().uncertain);
    let Reply::Sent { message_id, .. } = exact
        .confirm_composition(&native())
        .unwrap_or_else(|e| panic!("{}", e.message))
    else {
        panic!("the original source must confirm once");
    };
    wait_for("remote topic reaches Home", Duration::from_secs(8), || {
        group_butler_row(&home, &message_id).is_object()
    });
    let delivered = group_butler_row(&origin, &message_id);
    assert!(delivered.is_object());
    let root_check = format!(
        r#"
      local cfg=remuda._butler_operator_mail_config
      local row=assert(cfg.mail.operator_message({INBOX_TEST_OWNER:?}, {message_id:?}))
      local envelope=remuda.json.decode(row.envelope)
      assert(envelope.subject=='Exact topic' and row.body=='Independent root')
      assert(envelope.in_reply_to==nil and envelope.thread_scope==nil and #envelope.to==2)
      return 'exact root'
    "#
    );
    assert_eq!(eval_node(&origin, &root_check), "exact root");
    assert_eq!(
        eval_node(&origin, "return tostring(remuda._qa_compose_writes)"),
        "1"
    );

    assert_exact_new_chat(&home, &origin, &inbox, source);
}

fn activate_topic_member_and_lose_response(origin: &Node) {
    eval_node(
        origin,
        r#"
      local cfg=remuda._butler_managed_threads_config
      local ack=remuda._qa_group_ack
      assert(cfg.simple.store.finish_peer_group(cfg.simple.db,remuda._qa_group_invitation,
        ack.node,remuda.json.encode(ack)))
      local handler=remuda._butler_paired_inbox
      remuda._qa_compose_writes=0
      remuda._butler_paired_inbox=function(request,...)
        local result=handler(request,...)
        if request.kind=='scoped_compose' and request.action.mode=='submit' and result.compose=='committed' then
          remuda._qa_compose_writes=remuda._qa_compose_writes+1
          error('simulated lost compose response',0)
        end
        return result
      end
      return 'active'
    "#,
    );
}

fn assert_exact_new_chat(
    home: &Node,
    origin: &Node,
    inbox: &remuda::workspace::inbox::NativeInbox,
    source: remuda::workspace::inbox::InboxSource,
) {
    use remuda::workspace::inbox::{InboxSource, NativeInbox, Reply, Request};
    use remuda_core::workspace::inbox::{GroupRecipient, InboxOp, RecipientRole};

    let request = |subject: &str, body: &str, recipients: Vec<GroupRecipient>| {
        Request::Group(InboxOp::SendMany {
            subject: Some(subject.into()),
            text: body.into(),
            recipients,
        })
    };
    let native = || NativeInbox::new(&remuda::daemon::socket_path_in(&home.runtime, &home.name));
    let default = InboxSource::local(home.fingerprint());
    let group = vec![GroupRecipient {
        node: None,
        session: "butler".into(),
        role: RecipientRole::To,
        instance_id: eval_node(
            home,
            "return assert(remuda._butler_bus.agents.butler).instance_id",
        ),
    }];
    let compose = |body: &str, recipients: Vec<GroupRecipient>, source: InboxSource| {
        request("Default new chat", body, recipients)
            .scoped_with_request_id(source, None, "exact-new-chat".into())
            .unwrap_or_else(|e| panic!("{}", e.message))
            .prepare_composition(inbox, None)
            .unwrap_or_else(|e| panic!("{}", e.message))
    };
    let chat = compose("exact draft", group.clone(), default.clone());
    let sent = chat
        .submit_composition(inbox)
        .unwrap_or_else(|e| panic!("{}", e.message));
    let Reply::Sent { message_id, .. } = sent else {
        panic!("expected an exact New Chat root");
    };
    let after = [sqlite_state(home), sqlite_state(origin)];
    assert!(
        matches!(chat.confirm_composition(&native()), Ok(Reply::Sent {message_id: saved, ..}) if saved == message_id)
    );
    assert!(compose("changed draft", group.clone(), default)
        .confirm_composition(inbox)
        .is_err());
    assert!(compose("exact draft", group, source)
        .confirm_composition(inbox)
        .is_err());
    assert_eq!([sqlite_state(home), sqlite_state(origin)], after);
}

#[test]
#[ignore = "requires three isolated Nodes and the real Butler mod"]
fn explicit_group_reply_preserves_roles_and_confirms_without_resending() {
    use remuda::workspace::inbox::{InboxSource, NativeInbox, Reply, Request};
    use remuda_core::workspace::inbox::{GroupRecipient, GroupReplyTarget, InboxOp, RecipientRole};

    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let origin = operator_node("explicit-origin");
    let recipient = operator_node("explicit-new-member");
    let observer = operator_node("explicit-observer");
    let nodes = [&origin, &recipient, &observer];
    admit_nodes(&nodes);
    let listeners = nodes.map(Listener::start);
    for source in nodes {
        for (destination, listener) in nodes.into_iter().zip(&listeners) {
            if source.name != destination.name {
                point_client_at(source, destination, listener);
            }
        }
        boot_paired_inline_butler(source, &repo, "sleep 120");
    }
    seed_group_reply(&origin, &observer);
    lose_explicit_reply_acknowledgement(&origin);
    let recipient_at = |node: &Node, role| GroupRecipient {
        session: "butler".into(),
        instance_id: eval_node(
            node,
            "return assert(remuda._butler_bus.agents.butler).instance_id",
        ),
        node: Some(node.fingerprint()),
        role,
    };
    let source = InboxSource::local(origin.fingerprint());
    let target = GroupReplyTarget {
        source: origin.fingerprint(),
        operator_id: INBOX_TEST_OWNER.into(),
        thread_id: GUARDED_GROUP_ROOT.into(),
        message_id: GUARDED_GROUP_ROOT.into(),
    };
    let mut scoped = Request::Group(InboxOp::ThreadSend {
        message_id: target.message_id.clone(),
        text: "Only these To and CC recipients".into(),
        recipients: vec![
            recipient_at(&recipient, RecipientRole::To),
            recipient_at(&observer, RecipientRole::Cc),
        ],
    })
    .scoped(source, None)
    .and_then(|request| request.guard_explicit_reply(target))
    .unwrap_or_else(|error| panic!("{}", error.message));
    let socket = remuda::daemon::socket_path_in(&origin.runtime, &origin.name);
    let initial = NativeInbox::new(&socket);
    assert!(scoped
        .submit_explicit_reply(&initial)
        .unwrap()
        .is_err_and(|failure| failure.uncertain));
    let committed = sqlite_state(&origin);
    let Some(Ok(Reply::Sent {
        message_id,
        queued: false,
    })) = scoped.submit_explicit_reply(&NativeInbox::new(&socket))
    else {
        panic!("the exact delivery record must reconcile the lost response");
    };
    assert_eq!(sqlite_state(&origin), committed);
    wait_for("both explicit recipients", Duration::from_secs(12), || {
        group_butler_row(&recipient, &message_id).is_object()
            && group_butler_row(&observer, &message_id).is_object()
    });
    assert_eq!(
        group_butler_row(&origin, &message_id),
        serde_json::Value::Bool(false)
    );
    assert_eq!(
        eval_node(&origin, "return tostring(remuda._qa_explicit_submits)"),
        "1"
    );
}

fn lose_explicit_reply_acknowledgement(origin: &Node) {
    eval_node(
        origin,
        r#"
        local hook=remuda._butler_paired_inbox
        remuda._qa_explicit_submits=0
        remuda._butler_paired_inbox=function(request,...)
          local result=hook(request,...)
          if request.kind=='guarded_group_reply' and request.action.mode=='explicit_recipients'
              and request.action.intent.mode=='submit' then
            remuda._qa_explicit_submits=remuda._qa_explicit_submits+1
            if result.explicit_group=='confirmed' then error('isolated lost reply response',0) end
          end
          return result
        end
        return 'ok'
        "#,
    );
}
