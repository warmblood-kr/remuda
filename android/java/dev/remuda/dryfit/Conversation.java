package dev.remuda.dryfit;

import android.graphics.Typeface;
import android.text.Editable;
import android.text.InputType;
import android.text.TextWatcher;
import android.widget.EditText;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.util.concurrent.ConcurrentHashMap;

import dev.remuda.dryfit.MainActivity.Selection;

/** A phone view over the selected Remuda workspace's Butler inbox. */
final class Conversation {
    private static final ConcurrentHashMap<Selection, Reading> READING = new ConcurrentHashMap<>();
    private static final Cursor FIRST = new Cursor(null, null);
    private final MainActivity activity;

    Conversation(MainActivity activity) { this.activity = activity; }

    void reset() { READING.clear(); }

    private static Reading reading(Selection selection) {
        return READING.computeIfAbsent(selection, unused -> new Reading());
    }

    void resume(Selection selection) {
        Reading state = reading(selection);
        if (state.composing) {
            compose(selection, state.editorParent, null);
        } else if (state.opened != null) {
            try {
                drawMessage(selection, state.opened, state.openedPage);
            } catch (JSONException failure) {
                open(selection);
            }
        } else {
            open(selection);
        }
    }

    private void open(Selection selection) {
        Reading state = reading(selection);
        state.composing = false;
        state.opened = null;
        show(selection, state.cursor, null);
    }

    private void show(Selection selection, Cursor cursor, String notice) {
        Reading state = reading(selection);
        activity.run("Loading conversation…", () -> request(selection,
                action("list").put("after_seq", cursor.after)), page -> {
            state.cursor = cursor;
            drawList(selection, page, notice);
        }, () -> {
            header(selection);
            if (notice != null) activity.label(notice);
            activity.label("Conversation unavailable. Drafts are still here.");
            activity.action("Refresh", () -> open(selection));
            activity.action("Compose", () -> compose(selection, null, null));
            if (state.reply != null) {
                activity.action("Open reply draft", () -> compose(selection, state.reply, null));
            }
        });
    }

    private void drawList(Selection selection, JSONObject page, String notice) throws Exception {
        Reading state = reading(selection);
        header(selection);
        if (notice != null) activity.label(notice);
        activity.action("Compose", () -> leave(selection, () -> compose(selection, null, null)));
        if (state.reply != null) {
            activity.action("Open reply draft",
                    () -> leave(selection, () -> compose(selection, state.reply, null)));
        }
        activity.action("Refresh", () -> leave(selection, () -> open(selection)));
        Cursor current = state.cursor;
        if (current.previous != null) {
            activity.action("Older messages", () -> page(selection, current.previous));
        }
        JSONArray rows = page.getJSONArray("messages");
        if (rows.length() == 0) activity.label("No messages");
        for (int i = 0; i < rows.length(); i++) {
            JSONObject message = rows.getJSONObject(i);
            String subject = message.getString("subject");
            String prefix = message.isNull("in_reply_to") ? "" : "Reply · ";
            String unread = message.optBoolean("is_read") ? "" : "New · ";
            activity.action(unread + prefix + subject,
                    () -> leave(selection, () -> openMessage(selection, message, rows)));
            activity.label(author(message));
        }
        if (!page.isNull("next_after_seq")) {
            Cursor next = new Cursor(page.getLong("next_after_seq"), current);
            activity.action("Newer messages", () -> page(selection, next));
        }
        activity.restoreScroll(state.offset);
    }

    private void openMessage(Selection selection, JSONObject item, JSONArray page) {
        activity.run("Opening message…", () -> request(selection,
                action("open").put("message_id", item.getString("message_id"))),
                message -> drawMessage(selection, message, page),
                () -> activity.drawFailure(() -> show(selection, reading(selection).cursor, null)));
    }

    private void drawMessage(Selection selection, JSONObject message, JSONArray page) throws JSONException {
        Reading state = reading(selection);
        state.composing = false;
        state.opened = message;
        state.openedPage = page;
        activity.screen(selection.label + " / " + selection.session);
        activity.action("Sessions", () -> activity.openSessions(selection));
        activity.action("Back to conversation", () -> open(selection));
        activity.label(message.getString("subject")).setTypeface(Typeface.DEFAULT_BOLD);
        activity.label(author(message));
        activity.label(message.getString("text")).setTextIsSelectable(true);
        if (message.optBoolean("can_reply")) {
            activity.action("Reply", () -> compose(selection, message, null));
        }
        JSONArray documents = message.optJSONArray("documents");
        if (documents != null) {
            for (int i = 0; i < documents.length(); i++) {
                String uri = documents.getString(i);
                activity.action("Open " + uri.substring(uri.lastIndexOf('/') + 1),
                        () -> showDocument(selection, message, page, uri));
            }
        }
        for (int i = 0; i < page.length(); i++) {
            JSONObject relative = page.getJSONObject(i);
            if (relative.getString("thread_id").equals(message.getString("thread_id"))
                    && !relative.getString("message_id").equals(message.getString("message_id"))) {
                activity.action("In thread · " + relative.getString("subject"),
                        () -> openMessage(selection, relative, page));
            }
        }
    }

    private void showDocument(Selection selection, JSONObject message, JSONArray page, String uri) {
        Runnable back = () -> {
            try {
                drawMessage(selection, message, page);
            } catch (JSONException failure) {
                open(selection);
            }
        };
        activity.run("Opening document…", () -> {
            try {
                return (JSONObject) MainActivity.command(action("document").put("uri", uri));
            } catch (MainActivity.WorkspaceFailure failure) {
                return new JSONObject().put("error", failure.getMessage());
            }
        }, document -> {
            if (document.has("error")) {
                documentUnavailable(back, document.getString("error"));
                return;
            }
            activity.screen(document.getString("title"));
            activity.action("Back to message", back);
            activity.label(document.getString("text")).setTextIsSelectable(true);
        }, () -> documentUnavailable(back, "Could not open this document."));
    }

    private void documentUnavailable(Runnable back, String message) {
        activity.screen("Document unavailable");
        activity.action("Back to message", back);
        activity.label(message);
    }

    private void compose(Selection selection, JSONObject parent, String warning) {
        Reading state = reading(selection);
        state.composing = true;
        state.editorParent = parent;
        String replyTo = parent == null ? "" : parent.optString("message_id");
        ConversationDraft draft = state.drafts.computeIfAbsent(replyTo,
                unused -> new ConversationDraft());
        if (parent != null) state.reply = parent;
        activity.screen(selection.label + " / " + selection.session);
        activity.action("Sessions", () -> activity.openSessions(selection));
        activity.action("Back to conversation", () -> {
            state.composing = false;
            resume(selection);
        });
        if (parent != null) activity.label("Reply to " + parent.optString("subject"));
        if (warning != null) activity.label(warning);
        EditText editor = activity.field("Message");
        editor.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_MULTI_LINE
                | InputType.TYPE_TEXT_FLAG_CAP_SENTENCES);
        editor.setMinLines(3);
        editor.setMaxLines(10);
        editor.setText(draft.text());
        editor.setEnabled(draft.editable());
        editor.addTextChangedListener(new TextWatcher() {
            @Override public void beforeTextChanged(CharSequence value, int start, int count, int after) {}
            @Override public void onTextChanged(CharSequence value, int start, int before, int count) {
                draft.edit(value.toString());
            }
            @Override public void afterTextChanged(Editable value) {}
        });
        activity.action(draft.editable() ? "Send" : "Retry same message", () -> {
            if (draft.text().trim().isEmpty()) return;
            submit(selection, parent, replyTo, draft);
        });
    }

    private void submit(Selection selection, JSONObject parent, String replyTo,
                        ConversationDraft draft) {
        activity.run("Sending message…", () -> {
            ConversationDraft.Submission pending = draft.pending();
            String id = pending == null ? (String) MainActivity.command(action("request_id")) : pending.id;
            pending = draft.begin(id);
            try {
                JSONObject result = request(selection, action("submit")
                        .put("request_id", pending.id).put("text", pending.text)
                        .put("reply_to", replyTo.isEmpty() ? null : replyTo));
                draft.acknowledge(pending);
                return result;
            } catch (MainActivity.WorkspaceFailure failure) {
                if (!failure.uncertain) draft.reject(pending);
                throw failure;
            }
        }, result -> {
            Reading state = reading(selection);
            if (state.reply == parent) state.reply = null;
            state.composing = false;
            state.opened = null;
            show(selection, state.cursor, result.optBoolean("queued")
                    ? "Message queued" : "Message sent");
        }, () -> {
            String warning = draft.pending() == null ? "Could not prepare this message. Your draft is kept."
                    : draft.editable() ? "Butler rejected this message. Your draft is kept."
                    : "Delivery unconfirmed. Your draft is kept. Retry sends the same request.";
            compose(selection, parent, warning);
        });
    }

    private void header(Selection selection) {
        activity.sessionHeader(selection, () -> leave(selection, () -> activity.openSessions(selection)),
                "Terminal", () -> leave(selection, () -> activity.showTerminal(selection)));
    }

    private void leave(Selection selection, Runnable action) {
        reading(selection).offset = activity.scrollPosition();
        action.run();
    }

    private void page(Selection selection, Cursor cursor) {
        reading(selection).offset = 0;
        show(selection, cursor, null);
    }

    private static String author(JSONObject message) throws JSONException {
        return message.getJSONObject("from").getString("alias") + " · " + message.getString("created_at");
    }

    private static JSONObject action(String kind) throws JSONException {
        return new JSONObject().put("kind", kind);
    }

    private static JSONObject request(Selection selection, JSONObject command) throws Exception {
        return (JSONObject) MainActivity.command(action("inbox")
                .put("target", selection.target()).put("action", command));
    }

    private static final class Reading {
        Cursor cursor = FIRST;
        int offset;
        JSONObject reply;
        JSONObject opened;
        JSONArray openedPage;
        boolean composing;
        JSONObject editorParent;
        final ConcurrentHashMap<String, ConversationDraft> drafts = new ConcurrentHashMap<>();
    }

    private static final class Cursor {
        final Long after;
        final Cursor previous;

        Cursor(Long after, Cursor previous) {
            this.after = after;
            this.previous = previous;
        }
    }
}
