package dev.remuda.dryfit;

import android.app.Activity;
import android.graphics.Insets;
import android.graphics.Typeface;
import android.os.Build;
import android.os.Bundle;
import android.text.InputType;
import android.view.WindowInsets;
import android.view.inputmethod.EditorInfo;
import android.widget.Button;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.IOException;
import java.util.Arrays;
import java.util.concurrent.Callable;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

public final class MainActivity extends Activity {
    private static final ExecutorService WORK = Executors.newSingleThreadExecutor();
    private final Conversation conversation = new Conversation(this);
    private final SessionDrawer sessions = new SessionDrawer(this, conversation::resume);
    private LinearLayout content;
    private ScrollView scroll;
    private PairingStore store;

    @Override public void onCreate(Bundle saved) {
        super.onCreate(saved);
        store = new PairingStore(this);
        if (store.hasProfile()) {
            run("Restoring cluster…", () -> {
                store.restore();
                return catalog();
            }, this::showSessions, () -> drawFailure(this::showPairing));
        } else {
            showPairing();
        }
    }

    private void showPairing() {
        screen("Pair a cluster");
        EditText invite = field("Cluster invitation");
        invite.setInputType(InputType.TYPE_CLASS_TEXT
                | InputType.TYPE_TEXT_FLAG_MULTI_LINE | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        invite.setImeOptions(EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING);
        EditText pin = field("Issuer fingerprint from the Remuda node");
        pin.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        action("Pair", () -> {
            String line = invite.getText().toString();
            String fingerprint = pin.getText().toString();
            invite.getText().clear();
            run("Pairing…", () -> {
                byte[] key = NativeWorkspace.createKey();
                try {
                    String profile = (String) value(NativeWorkspace.pair(line, fingerprint, key));
                    store.save(profile, key);
                    conversation.reset();
                } finally {
                    Arrays.fill(key, (byte) 0);
                }
                return catalog();
            }, this::showSessions, () -> drawFailure(this::showPairing));
        });
    }

    static JSONArray catalog() throws Exception {
        return (JSONArray) value(NativeWorkspace.request("{\"kind\":\"catalog\"}"));
    }

    void loadSessions() {
        run("Loading sessions…", MainActivity::catalog, this::showSessions,
                () -> {
                    screen("Sessions");
                    label("Cluster temporarily unavailable");
                    action("Refresh", this::loadSessions);
                    action("Pair another cluster", this::showPairing);
                });
    }

    private void showSessions(JSONArray nodes) throws Exception {
        screen("Sessions");
        action("Drive", () -> new DriveView(this).open(this::loadSessions));
        action("Refresh", this::loadSessions);
        action("Pair another cluster", this::showPairing);
        sessions.populate(content, nodes, null, conversation::resume);
    }

    void showTerminal(Selection selection) {
        run("Loading terminal…", () -> (JSONArray) command(new JSONObject()
                .put("kind", "preview").put("target", selection.target())), rows -> {
            sessionHeader(selection, () -> sessions.open(selection, () -> showTerminal(selection)),
                    "Conversation", () -> conversation.resume(selection));
            StringBuilder terminal = new StringBuilder();
            for (int i = 0; i < rows.length(); i++) terminal.append(rows.getString(i)).append('\n');
            label(terminal.toString()).setTypeface(Typeface.MONOSPACE);
        }, () -> drawFailure(() -> sessionHeader(selection,
                () -> sessions.open(selection, () -> showTerminal(selection)),
                "Conversation", () -> conversation.resume(selection))));
    }

    void sessionHeader(Selection selection, Runnable sessions, String viewName, Runnable otherView) {
        screen(selection.label + " / " + selection.session);
        action("Sessions", sessions);
        action(viewName, otherView);
    }

    void openSessions(Selection selection) {
        sessions.open(selection, () -> conversation.resume(selection));
    }

    static Object command(JSONObject command) throws Exception {
        return value(NativeWorkspace.request(command.toString()));
    }

    static Object value(String json) throws Exception {
        JSONObject reply = new JSONObject(json);
        if (reply.has("error")) throw new WorkspaceFailure(reply.optBoolean("uncertain", true));
        return reply.get("value");
    }

    static final class WorkspaceFailure extends IOException {
        final boolean uncertain;

        WorkspaceFailure(boolean uncertain) {
            super("The authenticated workspace did not confirm this operation.");
            this.uncertain = uncertain;
        }
    }

    static final class Selection {
        final String node, label, session, instance;

        Selection(String node, String label, String session, String instance) {
            this.node = node;
            this.label = label;
            this.session = session;
            this.instance = instance;
        }

        JSONObject target() throws org.json.JSONException {
            return new JSONObject().put("node", node).put("session", session)
                    .put("instance_id", instance);
        }

        @Override public boolean equals(Object other) {
            if (!(other instanceof Selection)) return false;
            Selection selection = (Selection) other;
            return node.equals(selection.node) && session.equals(selection.session)
                    && instance.equals(selection.instance);
        }

        @Override public int hashCode() {
            return java.util.Objects.hash(node, session, instance);
        }
    }

    interface ViewResult<T> { void show(T result) throws Exception; }

    <T> void run(String pending, Callable<T> call, ViewResult<T> show, Runnable failed) {
        screen(pending);
        background(call, show, failed);
    }

    <T> void background(Callable<T> call, ViewResult<T> show, Runnable failed) {
        WORK.execute(() -> {
            try {
                T result = call.call();
                runOnUiThread(() -> {
                    if (isDestroyed()) return;
                    try {
                        show.show(result);
                    } catch (Exception exception) {
                        failed.run();
                    }
                });
            } catch (Exception | LinkageError exception) {
                runOnUiThread(() -> { if (!isDestroyed()) failed.run(); });
            }
        });
    }

    void drawFailure(Runnable back) {
        back.run();
        label("Could not load the workspace. Check pairing, connectivity, and access.");
    }

    EditText field(String hint) {
        EditText field = new EditText(this);
        field.setHint(hint);
        field.setSaveEnabled(false);
        content.addView(field);
        return field;
    }

    void action(String title, Runnable listener) {
        Button button = new Button(this);
        button.setText(title);
        button.setOnClickListener(view -> listener.run());
        content.addView(button);
    }

    TextView label(String text) {
        TextView view = new TextView(this);
        view.setText(text);
        view.setTextSize(16);
        content.addView(view);
        return view;
    }

    void screen(String title) {
        scroll = new ScrollView(this);
        content = new LinearLayout(this);
        content.setFocusableInTouchMode(true);
        content.setOrientation(LinearLayout.VERTICAL);
        int pad = (int) (16 * getResources().getDisplayMetrics().density);
        content.setPadding(pad, pad, pad, pad);
        if (Build.VERSION.SDK_INT >= 35) {
            LinearLayout container = content;
            scroll.setOnApplyWindowInsetsListener((view, value) -> {
                Insets bars = value.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.ime());
                container.setPadding(pad + bars.left, pad + bars.top, pad + bars.right, pad + bars.bottom);
                return value;
            });
        }
        scroll.addView(content);
        setContentView(scroll);
        content.requestFocus();
        label(title).setTextSize(23);
    }

    int scrollPosition() { return scroll.getScrollY(); }

    void restoreScroll(int position) {
        if (position == 0) return;
        ScrollView current = scroll;
        current.post(() -> { if (scroll == current) current.scrollTo(0, position); });
    }
}
