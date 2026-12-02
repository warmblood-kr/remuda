use super::*;
use crate::terminal::line_input::LineInput;
use crate::workspace::Session;
use gpui::{px, Modifiers, TestAppContext, VisualTestContext};
use remuda_core::{
    protocol::{Request as DaemonRequest, Response},
    workspace::inbox::InboxOp,
};
use serde_json::json;
use std::{io, sync::Mutex};

struct Fixture {
    requests: Arc<Mutex<Vec<InboxOp>>>,
    message: serde_json::Value,
}

impl Inbox for Fixture {
    fn supports(&self, selection: &Selection) -> bool {
        selection.peer.is_none()
    }

    fn request(&self, _: &Selection, request: InboxOp) -> io::Result<Response> {
        self.requests.lock().unwrap().push(request.clone());
        let response = match request {
            InboxOp::List {
                after_seq: Some(10),
                ..
            } => json!({ "messages": [] }),
            InboxOp::List { .. } => {
                json!({ "messages": [self.message.clone()], "next_after_seq": 10 })
            }
            InboxOp::Open { .. } => {
                let mut message = self.message.clone();
                message["is_read"] = json!(true);
                message
            }
            InboxOp::Reply { .. } => return Ok(Response::Uncertain),
            InboxOp::Send { .. } => json!({ "message_id": "sent" }),
        };
        Ok(Response::Value(response.to_string()))
    }
}

fn gui_for(window: &mut Window, cx: &mut Context<LocalGui>, row: Session) -> LocalGui {
    let mut gui = LocalGui::new();
    gui.catalog_state.sessions.replace(vec![row.clone()]);
    gui.preview_refresh.select(&Selection {
        peer: None,
        name: "unused".into(),
        instance: "unused".into(),
    });
    gui.preview_refresh.start_now().unwrap();
    gui.preview_refresh.invalidate();
    gui.select_session(None, row);
    let editor = LineInput::with_history(Default::default(), gui.platform.composer, window, cx);
    editor.insert("terminal draft", window, cx);
    gui.line_input = Some(editor);
    gui
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let button = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"));
    cx.simulate_click(button.center(), Modifiers::none());
}

fn state(gui: &LocalGui) -> &Conversation {
    &gui.conversation.drafts[gui.selection.as_ref().unwrap()]
}

fn wait_for(
    view: &Entity<LocalGui>,
    cx: &mut VisualTestContext,
    ready: impl Fn(&LocalGui) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if view.read_with(cx, |gui, _| ready(gui)) {
            return;
        }
        assert!(Instant::now() < deadline, "conversation action timed out");
        std::thread::sleep(Duration::from_millis(10));
        view.update_in(cx, |gui, window, cx| {
            gui.tick_conversation(window, cx);
            cx.notify();
        });
        cx.run_until_parked();
    }
}

fn set_draft(view: &Entity<LocalGui>, cx: &mut VisualTestContext, value: &str) {
    view.update_in(cx, |gui, window, cx| {
        state(gui)
            .editor
            .update(cx, |editor, cx| editor.set_value(value, window, cx));
        cx.notify();
    });
}

#[gpui::test]
fn toggling_conversation_keeps_the_exact_session_and_independent_drafts(cx: &mut TestAppContext) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                name: "agent".into(),
                instance_id: Some("instance-one".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.conversation = WorkspaceConversation::with_inbox(Fixture {
            requests: Arc::clone(&requests),
            message: json!({
                "message_id": "incoming",
                "thread_id": "original",
                "in_reply_to": "original",
                "from": {"alias": "agent", "kind": "agent"},
                "subject": "Re: Inquiry",
                "created_at": "2026-12-02 20:00:00",
                "text": "Answer\n".repeat(100),
                "is_read": false,
            }),
        });
        #[cfg(unix)]
        {
            gui.live = Some(crate::terminal::live_session::LiveSession::scripted(
                "printf 'remuda-input-v1\n'; while IFS= read -r value; do :; done",
            ));
        }
        gui.line_submission.queued(b"terminal draft\r".to_vec());
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(700.)));
    assert!(cx.debug_bounds("preview").is_some());
    let target = view.read_with(cx, |gui, _| gui.selection.clone().unwrap());
    click(cx, "session-mode-conversation");
    wait_for(&view, cx, |gui| state(gui).page.is_some());
    click(cx, "conversation-newer");
    wait_for(&view, cx, |gui| {
        state(gui).cursors.last() == Some(&Some(10))
    });
    assert!(cx.debug_bounds("conversation-open-incoming").is_none());
    click(cx, "conversation-older");
    wait_for(&view, cx, |gui| state(gui).cursors.last() == Some(&None));
    assert!(cx.debug_bounds("line-composer").is_none());
    click(cx, "conversation-open-incoming");
    wait_for(&view, cx, |gui| {
        state(gui)
            .opened
            .as_ref()
            .is_some_and(|message| message.is_read)
    });
    click(cx, "conversation-reply");
    set_draft(&view, cx, "답장 draft");
    let position = view.update(cx, |gui, _| {
        let scroll = &state(gui).scroll;
        scroll.set_offset(gpui::point(px(0.), px(-40.)));
        scroll.offset()
    });
    assert!(position.y < px(0.));
    click(cx, "session-mode-terminal");
    assert!(cx.debug_bounds("line-composer").is_some());
    view.read_with(cx, |gui, app| {
        assert_eq!(gui.selection.as_ref(), Some(&target));
        assert!(gui.live.is_none());
        assert!(gui.live_notice.unwrap().contains("unconfirmed"));
        assert_eq!(
            gui.line_input.as_ref().unwrap().bytes(app).unwrap(),
            b"terminal draft\r"
        );
    });
    click(cx, "session-mode-conversation");
    view.read_with(cx, |gui, app| {
        assert_eq!(gui.selection.as_ref(), Some(&target));
        assert_eq!(state(gui).editor.read(app).value().as_ref(), "답장 draft");
        assert_eq!(state(gui).scroll.offset(), position);
    });
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| state(gui).unconfirmed);
    click(cx, "conversation-send");
    view.read_with(cx, |gui, app| {
        assert_eq!(state(gui).editor.read(app).value().as_ref(), "답장 draft")
    });
    let requests = requests.lock().unwrap();
    let replies = requests
        .iter()
        .filter(|op| matches!(op, InboxOp::Reply { .. }))
        .collect::<Vec<_>>();
    assert!(matches!(replies.as_slice(), [InboxOp::Reply {
        session, instance_id, message_id, text
    }] if session == "agent" && instance_id == "instance-one" && message_id == "incoming" && text == "답장 draft"));
}

#[cfg(unix)]
#[gpui::test]
#[ignore = "requires an isolated default daemon running the Butler mailbox fixture"]
fn real_butler_conversation_sends_reads_and_replies(cx: &mut TestAppContext) {
    assert!(std::env::var_os("REMUDA_GUI_INBOX_ACCEPTANCE").is_some());
    let socket = remuda::daemon::socket_path("default");
    let request = |request| {
        remuda::connection::local::request_with_timeout(&socket, &request, Duration::from_secs(2))
            .unwrap()
    };
    let Response::Sessions(rows) = request(DaemonRequest::List) else {
        panic!("fixture daemon not available");
    };
    let row = crate::workspace::session::session_rows(rows, None)
        .into_iter()
        .find(|session| session.name == "butler" && session.alive)
        .unwrap();
    let (view, cx) = cx.add_window_view(|window, cx| gui_for(window, cx, row));
    cx.simulate_resize(gpui::size(px(1100.), px(700.)));
    click(cx, "session-mode-conversation");
    wait_for(&view, cx, |gui| state(gui).page.is_some());
    set_draft(&view, cx, "실제 결재 요청");
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| {
        state(gui)
            .page
            .as_ref()
            .is_some_and(|page| page.messages.len() == 1)
    });
    let original = view.read_with(cx, |gui, _| {
        state(gui).page.as_ref().unwrap().messages[0]
            .message_id
            .clone()
    });
    assert!(matches!(
        request(DaemonRequest::SendLine {
            name: "butler".into(),
            text: format!("probe {original}")
        }),
        Response::Ok
    ));
    let answer = "registered session answer";
    wait_for(&view, cx, |gui| {
        state(gui)
            .page
            .as_ref()
            .unwrap()
            .messages
            .iter()
            .any(|message| message.text == answer)
    });
    let reply = view.read_with(cx, |gui, _| {
        state(gui)
            .page
            .as_ref()
            .unwrap()
            .messages
            .iter()
            .find(|message| message.text == answer)
            .unwrap()
            .message_id
            .clone()
    });
    click(
        cx,
        Box::leak(format!("conversation-open-{reply}").into_boxed_str()),
    );
    wait_for(&view, cx, |gui| {
        state(gui).opened.as_ref().is_some_and(|message| {
            message.is_read && message.text.contains("registered session answer")
        })
    });
    click(cx, "conversation-reply");
    set_draft(&view, cx, "확인했습니다");
    click(cx, "session-mode-terminal");
    assert!(cx.debug_bounds("line-composer").is_some());
    click(cx, "session-mode-conversation");
    view.read_with(cx, |gui, app| {
        assert_eq!(state(gui).editor.read(app).value().as_ref(), "확인했습니다");
        assert_eq!(
            gui.line_input.as_ref().unwrap().bytes(app).unwrap(),
            b"terminal draft\r"
        );
    });
    click(cx, "conversation-send");
    let follow_up = "확인했습니다";
    wait_for(&view, cx, |gui| {
        state(gui)
            .page
            .as_ref()
            .unwrap()
            .messages
            .iter()
            .any(|message| message.text == follow_up)
    });
    let sent = view.read_with(cx, |gui, _| {
        state(gui)
            .page
            .as_ref()
            .unwrap()
            .messages
            .iter()
            .find(|message| message.text == follow_up)
            .unwrap()
            .message_id
            .clone()
    });
    let Response::Value(opened) = request(DaemonRequest::LocalOperatorInbox(InboxOp::Open {
        message_id: sent,
    })) else {
        panic!("typed inbox did not return the follow-up");
    };
    let message: serde_json::Value = serde_json::from_str(&opened).unwrap();
    assert_eq!(message["in_reply_to"], reply);
    assert_eq!(message["thread_id"], original);
    assert_eq!(message["text"], "확인했습니다");
}

#[gpui::test]
fn paired_phone_geometry_keeps_the_tablet_terminal_default(cx: &mut TestAppContext) {
    let (_, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                name: "worker".into(),
                instance_id: Some("instance".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.phone = crate::workspace::phone::PhoneNavigation::paired();
        gui
    });
    cx.simulate_resize(gpui::size(px(1080.), px(780.)));
    assert!(cx.debug_bounds("session-drawer-toggle").is_none());
    assert!(cx.debug_bounds("preview").is_some());
    cx.simulate_resize(gpui::size(px(874.), px(402.)));
    assert!(cx.debug_bounds("session-drawer-toggle").is_some());
    assert!(cx.debug_bounds("preview").is_none());
    assert!(cx.debug_bounds("conversation-pane").is_some());
}
