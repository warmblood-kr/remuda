use super::*;
use crate::workspace::Session;
use gpui::{px, Modifiers, TestAppContext, VisualTestContext};
use remuda_core::{protocol::Response, workspace::inbox::InboxOp};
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
            InboxOp::List { .. } => json!({ "messages": [self.message.clone()] }),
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

fn gui_for(row: Session) -> LocalGui {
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
fn conversation_holds_a_pinned_reply_when_confirmation_is_lost(cx: &mut TestAppContext) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (view, cx) = cx.add_window_view(|_, _| {
        let mut gui = gui_for(Session {
            name: "agent".into(),
            instance_id: Some("instance-one".into()),
            alive: true,
            unavailable: false,
            mouse_tracking: false,
            decoration: None,
            leader: None,
            remote_leader: None,
        });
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
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(700.)));
    click(cx, "session-mode-conversation");
    wait_for(&view, cx, |gui| state(gui).page.is_some());
    click(cx, "conversation-open-incoming");
    wait_for(&view, cx, |gui| {
        state(gui)
            .opened
            .as_ref()
            .is_some_and(|message| message.is_read)
    });
    click(cx, "conversation-reply");
    set_draft(&view, cx, "답장 draft");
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
