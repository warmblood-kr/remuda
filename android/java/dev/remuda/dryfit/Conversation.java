package dev.remuda.dryfit;

import android.graphics.Typeface;
import android.view.Gravity;
import android.view.View;
import android.widget.LinearLayout;
import android.widget.TextView;
import android.text.Editable;
import android.text.InputType;
import android.text.TextWatcher;
import android.widget.EditText;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.util.HashMap;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;

import dev.remuda.dryfit.MainActivity.Selection;

import static dev.remuda.dryfit.WorkspaceStyle.*;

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
        } else if (state.threadId != null && state.thread != null) {
            try {
                drawThread(selection, state.thread);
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
        state.threadId = null;
        state.thread = null;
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
        LinearLayout toolbar = header(selection);
        if (notice != null) activity.label(notice);
        activity.iconAction(toolbar, "+", "New message",
                () -> leave(selection, () -> compose(selection, null, null))).setTextColor(MINT);
        activity.iconAction(toolbar, "↻", "Refresh", () -> leave(selection, () -> open(selection)));
        if (state.reply != null) {
            activity.action("Open reply draft", () -> leave(selection,
                    () -> compose(selection, state.reply, null)));
        }
        Cursor current = state.cursor;
        if (current.previous != null) {
            activity.action("Older messages", () -> page(selection, current.previous));
        }
        JSONArray rows = page.getJSONArray("messages");
        Map<String, Topic> topics = new java.util.LinkedHashMap<>();
        for (int i = 0; i < rows.length(); i++) {
            JSONObject message = rows.getJSONObject(i);
            if (message.has("receipt_of") && !message.isNull("receipt_of")) continue;
            String id = message.getString("thread_id");
            Topic topic = topics.remove(id);
            if (topic == null) topic = new Topic(id, subject(message));
            topic.latest = message;
            if (message.getString("message_id").equals(id)) topic.title = subject(message);
            if (!outbound(message) && !message.optBoolean("is_read")) topic.unread++;
            topics.put(id, topic);
        }
        LinearLayout content = activity.content();
        space(content, 6);
        if (topics.isEmpty()) activity.secondary("No messages");
        java.util.List<Topic> newestFirst = new java.util.ArrayList<>(topics.values());
        java.util.Collections.reverse(newestFirst);
        String latestDay = newestFirst.isEmpty() ? "" :
                ConversationTime.day(newestFirst.get(0).latest.optString("created_at"));
        for (Topic topic : newestFirst) {
            space(content, 8);
            LinearLayout card = column(activity);
            card.setPadding(dp(activity, 12), dp(activity, 9), dp(activity, 12), dp(activity, 9));
            card.setBackground(box(activity, PANEL, BORDER, 10));
            LinearLayout subjectLine = line(activity);
            if (topic.unread > 0) addUnreadDot(subjectLine);
            TextView title = text(activity, topic.title, 17, TEXT, topic.unread > 0);
            subjectLine.addView(title, new LinearLayout.LayoutParams(0, -2, 1));
            String timestamp = topic.latest.optString("created_at");
            String day = ConversationTime.day(timestamp);
            String when = day.equals(latestDay) ? ConversationTime.minute(timestamp) :
                    day.isEmpty() ? "" : day.substring(5).replace('-', '/');
            TextView date = text(activity, when, 12, MUTED, false);
            date.setPadding(dp(activity, 8), 0, 0, 0);
            subjectLine.addView(date);
            card.addView(subjectLine);
            card.addView(text(activity, author(topic.latest, selection), 12, MUTED, false));
            TextView preview = text(activity, excerpt(topic.latest.getString("text"), 95), 14, TEXT, false);
            preview.setMaxLines(2);
            card.addView(preview);
            card.setContentDescription(topic.title + (topic.unread > 0 ? ", " + topic.unread + " unread" : "")
                    + ", " + author(topic.latest, selection)
                    + (timestamp.isEmpty() ? "" : ", " + timestamp) + ", " + preview.getText());
            card.setFocusable(true);
            card.setOnClickListener(unused -> leave(selection, () -> openThread(selection, topic, FIRST)));
            content.addView(card);
        }
        if (!page.isNull("next_after_seq")) {
            Cursor next = new Cursor(page.getLong("next_after_seq"), current);
            activity.action("Newer messages", () -> page(selection, next));
        }
        activity.restoreScroll(state.offset);
    }

    private void openThread(Selection selection, Topic topic, Cursor cursor) {
        Reading state = reading(selection);
        if (!topic.id.equals(state.threadId) || cursor != state.threadCursor) state.threadOffset = 0;
        activity.run("Opening topic…", () -> request(selection, action("thread")
                .put("thread_id", topic.id).put("after_seq", cursor.after)), page -> {
            state.threadId = topic.id;
            state.threadTitle = topic.title;
            state.threadCursor = cursor;
            state.thread = page;
            drawThread(selection, page);
        }, () -> activity.drawFailure(() -> show(selection, state.cursor, null)));
    }

    private View drawThread(Selection selection, JSONObject page) throws JSONException {
        Reading state = reading(selection);
        activity.screen(state.threadTitle, true);
        activity.secondary(activity.chrome(), selection.label + " / " + selection.session);
        LinearLayout bar = activity.actions(activity.chrome());
        activity.action(bar, "Topics", false, () -> open(selection));
        activity.workspaceMenu(selection, this::resume, () -> {
            state.threadOffset = activity.scrollPosition();
            return () -> resume(selection);
        });
        activity.action(bar, "Terminal", false, () -> rememberThread(selection,
                () -> activity.showTerminal(selection)));
        Cursor cursor = state.threadCursor;
        Topic topic = new Topic(state.threadId, state.threadTitle);
        if (cursor.previous != null) activity.action("Older replies", () -> openThread(selection, topic, cursor.previous));
        JSONArray messages = page.getJSONArray("messages");
        JSONObject latestReply = null;
        View replyAnchor = null;
        Map<String, JSONObject> related = new HashMap<>();
        Map<String, String> receipts = new HashMap<>();
        for (int i = 0; i < messages.length(); i++) {
            JSONObject message = messages.getJSONObject(i);
            related.put(message.getString("message_id"), message);
            if (!message.isNull("receipt_of")) {
                receipts.put(message.getString("receipt_of"), message.getJSONObject("from").getString("alias"));
            } else if (canReply(selection, message)) {
                latestReply = message;
            }
        }
        if (messages.length() == 0) activity.secondary("This page has no replies");
        String lastDay = "";
        for (int i = 0; i < messages.length(); i++) {
            JSONObject message = messages.getJSONObject(i);
            if (!message.isNull("receipt_of")) continue;
            String day = ConversationTime.day(message.optString("created_at"));
            if (!day.isEmpty() && !day.equals(lastDay)) {
                space(activity.content(), 7);
                TextView separator = activity.secondary(day);
                separator.setGravity(Gravity.CENTER);
                lastDay = day;
            }
            View bubble = drawBubble(selection, message, related.get(message.optString("in_reply_to")),
                    receipts.get(message.getString("message_id")), message != latestReply && canReply(selection, message));
            if (state.composing && state.editorParent != null
                    && state.editorParent.getString("message_id").equals(message.getString("message_id"))) {
                replyAnchor = bubble;
            }
        }
        if (!page.isNull("next_after_seq")) {
            Cursor next = new Cursor(page.getLong("next_after_seq"), cursor);
            activity.action("Newer replies", () -> openThread(selection, topic, next));
        }
        if (!state.composing && latestReply != null) {
            JSONObject parent = latestReply;
            TextView reply = activity.action(activity.actions(activity.footer()), "Reply", false,
                    () -> beginReply(selection, parent));
            describe(reply, "Reply to " + selection.session);
        }
        activity.restoreScroll(state.threadOffset);
        return replyAnchor;
    }

    private View drawBubble(Selection selection, JSONObject message, JSONObject parent, String receipt,
                            boolean reply)
            throws JSONException {
        LinearLayout content = activity.content();
        space(content, 15);
        boolean mine = outbound(message);
        boolean unread = !mine && !message.optBoolean("is_read");
        String timestamp = message.optString("created_at");
        String sender = author(message, selection);
        LinearLayout byline = line(activity);
        if (mine) byline.setGravity(Gravity.END | Gravity.CENTER_VERTICAL);
        if (unread) addUnreadDot(byline);
        TextView name = text(activity, sender, 13, TEXT, true);
        byline.addView(name);
        String minute = ConversationTime.minute(timestamp);
        if (!minute.isEmpty()) {
            TextView time = text(activity, minute, 12, MUTED, false);
            time.setPadding(dp(activity, 8), 0, 0, 0);
            byline.addView(time);
        }
        describe(byline, sender + (unread ? ", Unread" : "")
                + (timestamp.isEmpty() ? "" : ", " + timestamp));
        content.addView(byline);
        space(content, 4);
        LinearLayout bubble = column(activity);
        int pad = dp(activity, 10);
        bubble.setPadding(pad, pad, pad, pad);
        bubble.setBackground(box(activity, mine ? OUTBOUND : PANEL, mine ? BLUE_EDGE : BORDER, 10));
        LinearLayout.LayoutParams layout = new LinearLayout.LayoutParams(-1, -2);
        if (mine) layout.setMarginStart(dp(activity, 16));
        else layout.setMarginEnd(dp(activity, 16));
        content.addView(bubble, layout);
        if (parent != null) {
            TextView quote = text(activity, excerpt(parent.getString("text"), 95), 12, MUTED, false);
            quote.setMaxLines(1);
            quote.setEllipsize(android.text.TextUtils.TruncateAt.END);
            quote.setBackground(box(activity, SURFACE, 0, 4));
            quote.setPadding(dp(activity, 7), dp(activity, 4), dp(activity, 7), dp(activity, 4));
            bubble.addView(quote);
            space(bubble, 5);
        }
        JSONArray links = message.optJSONArray("documents");
        String body = message.getString("text");
        if (links != null) {
            for (int i = 0; i < links.length(); i++) body = body.replace(links.getString(i), "");
        }
        TextView prose = text(activity, body.trim(), 17, TEXT, false);
        prose.setLineSpacing(dp(activity, 2), 1f);
        prose.setTextIsSelectable(true);
        bubble.addView(prose);
        if (links != null) {
            for (int i = 0; i < links.length(); i++) {
                String uri = links.getString(i);
                space(bubble, 6);
                String filename = uri.substring(uri.lastIndexOf('/') + 1);
                TextView document = button(activity, filename, false,
                        () -> rememberThread(selection, () -> showDocument(selection, uri)));
                describe(document, "Open " + filename);
                bubble.addView(document, -2, -2);
            }
        }
        if (receipt != null) {
            TextView status = activity.secondary("✓✓");
            status.setGravity(Gravity.END);
            describe(status, "Read by " + receipt);
        }
        if (reply || unread) {
            LinearLayout actions = activity.actions();
            if (reply) activity.action(actions, "Reply", false,
                    () -> beginReply(selection, message));
            if (unread) activity.iconAction(actions, "✓", "Mark read", () -> markRead(selection, message));
        }
        return bubble;
    }

    private static boolean canReply(Selection selection, JSONObject message) throws JSONException {
        return message.optBoolean("can_reply")
                && selection.session.equalsIgnoreCase(message.getJSONObject("from").getString("alias"));
    }

    private void beginReply(Selection selection, JSONObject parent) {
        rememberThread(selection, () -> {
            EditText editor = compose(selection, parent, null);
            if (editor.isEnabled()) {
                editor.requestFocus();
                editor.setSelection(editor.length());
                editor.post(() -> editor.getContext().getSystemService(android.view.inputmethod.InputMethodManager.class)
                        .showSoftInput(editor, android.view.inputmethod.InputMethodManager.SHOW_IMPLICIT));
            }
        });
    }

    private void markRead(Selection selection, JSONObject message) {
        Reading state = reading(selection);
        JSONObject page = state.thread;
        if (page == null) return;
        rememberThread(selection, () -> activity.run("Marking message read…", () -> request(selection,
                action("open").put("message_id", message.getString("message_id"))), updated -> {
            message.put("is_read", updated.optBoolean("is_read"));
            resume(selection);
        }, () -> {
            resume(selection);
            activity.secondary("Could not mark this message read. Try again.");
        }));
    }

    private void rememberThread(Selection selection, Runnable action) {
        reading(selection).threadOffset = activity.scrollPosition();
        action.run();
    }

    private void showDocument(Selection selection, String uri) {
        new DriveView(activity).document(uri, "Back to topic", () -> resume(selection));
    }

    private EditText compose(Selection selection, JSONObject parent, String warning) {
        Reading state = reading(selection);
        state.composing = true;
        state.editorParent = parent;
        String replyTo = parent == null ? "" : parent.optString("message_id");
        ConversationDraft draft = state.drafts.computeIfAbsent(replyTo,
                unused -> new ConversationDraft());
        if (parent != null) state.reply = parent;
        LinearLayout controls = null;
        View replyAnchor = null;
        if (parent != null && state.thread != null) {
            try {
                replyAnchor = drawThread(selection, state.thread);
                controls = activity.footer();
            } catch (JSONException malformedPage) {
                // Keep the reply address and draft available if its thread cannot be drawn.
            }
        }
        boolean inline = controls != null;
        if (!inline) {
            activity.screen(parent == null ? "New message" : "Reply");
            LinearLayout bar = activity.actions();
            activity.action(bar, "Topics", false, () -> {
                state.composing = false;
                resume(selection);
            });
            activity.workspaceMenu(selection, this::resume, () -> () -> resume(selection));
            controls = activity.content();
            space(controls, 12);
        }
        activity.secondary(controls, "To · " + selection.label + " / " + selection.session);
        if (parent != null) {
            String excerpt = excerpt(parent.optString("text"), 95);
            TextView parentQuote = activity.secondary(controls, excerpt);
            describe(parentQuote, "In reply to " + excerpt);
            parentQuote.setMaxLines(inline ? 1 : 3);
            parentQuote.setEllipsize(android.text.TextUtils.TruncateAt.END);
        } else {
            EditText subject = activity.field("Subject (optional)");
            subject.setSingleLine(true);
            trackDraft(subject, draft.subject(), draft.editable(), draft::editSubject);
        }
        if (warning != null) activity.secondary(controls, warning);
        EditText editor = activity.field(controls, "Message");
        editor.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_MULTI_LINE
                | InputType.TYPE_TEXT_FLAG_CAP_SENTENCES);
        editor.setMinLines(inline ? 2 : 3);
        editor.setMaxLines(inline ? 4 : 10);
        LinearLayout actions = activity.actions(controls);
        actions.setGravity(Gravity.END);
        JSONArray documents = parent == null ? null : parent.optJSONArray("documents");
        if (inline && documents != null && documents.length() == 1) {
            activity.action(actions, "Attachment", false,
                    () -> rememberThread(selection, () -> showDocument(selection, documents.optString(0))));
        }
        TextView send = activity.action(actions, draft.editable() ? "Send" : "Retry same message", true,
                () -> { if (!draft.text().trim().isEmpty()) submit(selection, parent, replyTo, draft); });
        Runnable updateSend = () -> {
            boolean ready = !draft.text().trim().isEmpty();
            send.setEnabled(ready);
            send.setAlpha(ready ? 1f : .5f);
        };
        trackDraft(editor, draft.text(), draft.editable(), value -> {
            draft.edit(value);
            updateSend.run();
        });
        updateSend.run();
        if (replyAnchor != null) activity.anchorMessage(replyAnchor);
        return editor;
    }

    private static void trackDraft(EditText editor, String value, boolean editable,
                                   java.util.function.Consumer<String> onEdit) {
        editor.setText(value);
        editor.setEnabled(editable);
        editor.addTextChangedListener(new TextWatcher() {
            @Override public void beforeTextChanged(CharSequence value, int start, int count, int after) {}
            @Override public void onTextChanged(CharSequence value, int start, int before, int count) {
                onEdit.accept(value.toString());
            }
            @Override public void afterTextChanged(Editable value) {}
        });
    }

    private void submit(Selection selection, JSONObject parent, String replyTo,
                        ConversationDraft draft) {
        activity.run("Sending message…", () -> {
            ConversationDraft.Submission pending = draft.pending();
            String id = pending == null ? (String) activity.command(action("request_id")) : pending.id;
            pending = draft.begin(id);
            try {
                JSONObject result = request(selection, action("submit")
                        .put("request_id", pending.id).put("text", pending.text)
                        .put("subject", pending.subject.isEmpty() ? null : pending.subject)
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
            state.thread = null;
            state.threadId = null;
            show(selection, state.cursor, result.optBoolean("queued")
                    ? "Message queued" : "Message sent");
        }, () -> {
            String warning = draft.pending() == null ? "Could not prepare this message. Your draft is kept."
                    : draft.editable() ? "Butler rejected this message. Your draft is kept."
                    : "Delivery unconfirmed. Your draft is kept. Retry sends the same request.";
            compose(selection, parent, warning);
        });
    }

    private LinearLayout header(Selection selection) {
        activity.screen("Topics");
        activity.secondary(selection.label + " / " + selection.session);
        LinearLayout toolbar = activity.actions();
        activity.workspaceMenu(selection, this::resume, () -> {
            reading(selection).offset = activity.scrollPosition();
            return () -> resume(selection);
        });
        activity.action(toolbar, "Terminal", false, () -> leave(selection, () -> activity.showTerminal(selection)));
        return toolbar;
    }

    private void leave(Selection selection, Runnable action) {
        reading(selection).offset = activity.scrollPosition();
        action.run();
    }

    private void page(Selection selection, Cursor cursor) {
        reading(selection).offset = 0;
        show(selection, cursor, null);
    }

    private String author(JSONObject message, Selection selection) throws JSONException {
        JSONObject sender = message.getJSONObject("from");
        String name = outbound(message) ? "You" : sender.getString("alias");
        String host = sender.optString("host", "");
        if (!host.isEmpty() && !host.equals("null")) {
            String node = activity.nodeLabel(host);
            if (!node.equals(selection.label)) name += " @ " + node;
        }
        return name;
    }

    private static boolean outbound(JSONObject message) {
        JSONObject sender = message.optJSONObject("from");
        return sender != null && sender.optString("kind").equals("operator");
    }

    private static String subject(JSONObject message) {
        return message.optString("subject").replaceFirst("(?i)^Re: +", "");
    }

    private static String excerpt(String body, int limit) {
        String oneLine = body.replaceAll("remuda:///\\S+", "").replaceAll("\\s+", " ").trim();
        int size = oneLine.codePointCount(0, oneLine.length());
        return size <= limit ? oneLine : oneLine.substring(0, oneLine.offsetByCodePoints(0, limit)) + "…";
    }

    private static final class Topic {
        final String id;
        String title;
        JSONObject latest;
        int unread;

        Topic(String id, String title) {
            this.id = id;
            this.title = title;
        }
    }

    private static JSONObject action(String kind) throws JSONException {
        return new JSONObject().put("kind", kind);
    }

    private JSONObject request(Selection selection, JSONObject command) throws Exception {
        return (JSONObject) activity.command(action("inbox")
                .put("target", selection.target()).put("action", command));
    }

    private static final class Reading {
        Cursor cursor = FIRST;
        int offset;
        JSONObject reply;
        String threadId, threadTitle;
        JSONObject thread;
        Cursor threadCursor = FIRST;
        int threadOffset;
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
