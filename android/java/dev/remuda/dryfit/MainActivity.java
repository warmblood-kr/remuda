package dev.remuda.dryfit;

import android.app.Activity;
import android.content.Intent;
import android.graphics.Color;
import android.graphics.Insets;
import android.graphics.Rect;
import android.graphics.Typeface;
import android.os.Build;
import android.os.Bundle;
import android.text.InputType;
import android.view.View;
import android.view.MotionEvent;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputMethodManager;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.IOException;
import java.util.Arrays;
import java.util.concurrent.Callable;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.function.Supplier;

import static dev.remuda.dryfit.WorkspaceStyle.*;

public class MainActivity extends Activity {
    private static final ExecutorService WORK = Executors.newSingleThreadExecutor();
    private final Conversation conversation = new Conversation(this);
    private WorkspaceSidebar sidebar;
    private OnBackInvokedCallback workspaceBack;
    private Runnable documentBack;
    private Selection activeSelection;
    private LinearLayout titleBar;
    private final ConcurrentHashMap<String, String> nodeLabels = new ConcurrentHashMap<>();
    private LinearLayout content;
    private LinearLayout chrome;
    private LinearLayout footer;
    private ScrollView scroll;
    private DocumentWebView documentPreview;
    private View readingAnchor;
    private PairingStore store;

    @Override public void onCreate(Bundle saved) {
        super.onCreate(saved);
        store = new PairingStore(this);
        sidebar = new WorkspaceSidebar(this);
        if (!openInvitation(getIntent())) startWorkspace();
    }

    void startWorkspace() {
        if (store.hasProfile()) {
            run("Restoring cluster…", () -> {
                store.restore();
                return catalog();
            }, this::showSessions, () -> drawFailure(this::showPairing));
        } else {
            showPairing();
        }
    }

    @Override protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        openInvitation(intent);
    }

    private boolean openInvitation(Intent intent) {
        if (intent == null || !Intent.ACTION_VIEW.equals(intent.getAction()) || intent.getData() == null) {
            return false;
        }
        String link = intent.getDataString();
        intent.setData(null);
        try {
            JSONObject invite = (JSONObject) value(NativeWorkspace.inspectInvitation(link));
            String fingerprint = invite.getString("fingerprint");
            String line = invite.getString("invitation");
            screen("Pair Remuda Browser");
            label(invite.getString("address"));
            label(fingerprint).setTextIsSelectable(true);
            secondary("Compare the fingerprint with the desktop invitation.");
            if (store.hasProfile()) secondary("Pairing replaces this device’s saved cluster.");
            LinearLayout controls = actions();
            action(controls, "Fingerprint matches · Pair", true, () -> pair(line, fingerprint));
            action(controls, "Cancel", false, this::startWorkspace);
        } catch (Exception failure) {
            screen("Invalid Browser invitation");
            action(actions(), "Back", false, this::startWorkspace);
        }
        return true;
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
            pair(line, fingerprint);
        });
    }

    private void pair(String line, String fingerprint) {
        run("Pairing…", () -> {
            byte[] key = NativeWorkspace.createKey();
            try {
                String profile = (String) value(NativeWorkspace.pair(line, fingerprint, key));
                store.save(profile, key);
                nodeLabels.clear();
                conversation.reset();
            } finally {
                Arrays.fill(key, (byte) 0);
            }
            return catalog();
        }, nodes -> {
            sidebar.reset();
            showSessions(nodes);
        }, () -> drawFailure(this::showPairing));
    }

    JSONArray catalog() throws Exception {
        JSONArray nodes = (JSONArray) command(new JSONObject().put("kind", "catalog"));
        for (int i = 0; i < nodes.length(); i++) {
            JSONObject node = nodes.getJSONObject(i);
            nodeLabels.put("cluster:" + node.getString("fingerprint"), node.getString("label"));
            if (node.optBoolean("issuer")) nodeLabels.put("local", node.getString("label"));
        }
        return nodes;
    }

    String nodeLabel(String host) { return nodeLabels.getOrDefault(host, host); }

    void loadSessions() {
        run("Loading sessions…", this::catalog, this::showSessions,
                () -> {
                    screen("Sessions");
                    label("Cluster temporarily unavailable");
                    action("Refresh", this::loadSessions);
                    action("Pair another cluster", this::showPairing);
                });
    }

    private void showSessions(JSONArray nodes) {
        screen("Remuda");
        sidebar.catalog(nodes);
        workspaceMenu(null, conversation::resume, () -> () -> showSessions(nodes));
        action("Choose a session", sidebar::show);
        action("Pair another cluster", this::showPairing);
    }

    void showTerminal(Selection selection) { showTerminal(selection, "", 0); }

    private void showTerminal(Selection selection, String draft, int scrollY) {
        run("Loading terminal…", () -> (JSONArray) command(new JSONObject()
                .put("kind", "preview").put("target", selection.target())), rows -> {
            terminalHeader(selection);
            StringBuilder terminal = new StringBuilder();
            for (int i = 0; i < rows.length(); i++) terminal.append(rows.getString(i)).append('\n');
            TextView snapshot = label(terminal.toString());
            snapshot.setTypeface(Typeface.MONOSPACE);
            snapshot.setTextIsSelectable(true);
            EditText editor = terminalComposer(selection, draft);
            workspaceMenu(selection, this::showTerminal, () -> {
                String currentDraft = editor.getText().toString();
                int offset = scrollPosition();
                return () -> showTerminal(selection, currentDraft, offset);
            });
            restoreScroll(scrollY);
        }, () -> drawFailure(() -> {
            terminalHeader(selection);
            EditText editor = terminalComposer(selection, draft);
            workspaceMenu(selection, this::showTerminal, () -> {
                String currentDraft = editor.getText().toString();
                return () -> showTerminal(selection, currentDraft, scrollY);
            });
        }));
    }

    private EditText terminalComposer(Selection selection, String draft) {
        EditText editor = field(footer, "Terminal input");
        editor.setText(draft);
        editor.setSingleLine(true);
        editor.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        editor.setImeOptions(EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING);
        TextView status = secondary(footer, "");
        LinearLayout terminal = content;
        TextView send = action(actions(footer), "Send line", true, () -> {});
        send.setOnClickListener(view -> {
            String text = editor.getText().toString();
            if (text.trim().isEmpty()) return;
            send.setEnabled(false);
            status.setText("Sending…");
            background(() -> (JSONObject) command(new JSONObject().put("kind", "terminal_line")
                    .put("target", selection.target()).put("line", text)), result -> {
                if (content != terminal) return;
                if (result.optBoolean("applied")) showTerminal(selection);
                else {
                    status.setText(result.optString("notice"));
                    send.setEnabled(true);
                }
            }, () -> {
                if (content != terminal) return;
                status.setText("Input outcome unconfirmed. Check the terminal before sending again.");
                send.setEnabled(true);
            });
        });
        return editor;
    }

    private void terminalHeader(Selection selection) {
        screen("Terminal", true);
        secondary(chrome, selection.label + " / " + selection.session);
        action(actions(chrome), "Conversation", false, () -> conversation.resume(selection));
        space(content, 8);
    }

    void workspaceMenu(Selection selection, SessionDrawer.Pick pick, Supplier<Runnable> captureReturn) {
        activeSelection = selection;
        sidebar.renderMenu(titleBar, selection, pick, captureReturn);
    }

    void sidebarBackChanged(boolean open) {
        if (Build.VERSION.SDK_INT < 33) return;
        boolean enabled = open || documentBack != null;
        if (enabled && workspaceBack == null) {
            workspaceBack = this::onBackPressed;
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_DEFAULT, workspaceBack);
        } else if (!enabled && workspaceBack != null) {
            getOnBackInvokedDispatcher().unregisterOnBackInvokedCallback(workspaceBack);
            workspaceBack = null;
        }
    }

    @Override public void onBackPressed() {
        if (sidebar.back()) return;
        if (documentBack != null) documentBack.run();
        else super.onBackPressed();
    }

    Object command(JSONObject command) throws Exception {
        return value(NativeWorkspace.request(command.toString()));
    }

    static Object value(String json) throws Exception {
        JSONObject reply = new JSONObject(json);
        if (reply.has("error")) {
            throw new WorkspaceFailure(reply.getString("error"), reply.optBoolean("uncertain", true));
        }
        return reply.get("value");
    }

    static final class WorkspaceFailure extends IOException {
        final boolean uncertain;

        WorkspaceFailure(String message, boolean uncertain) {
            super(message);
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
        LinearLayout expected = content;
        background(call, result -> {
            if (content == expected) show.show(result);
        }, () -> {
            if (content == expected) failed.run();
        });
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
        return field(content, hint);
    }

    EditText field(LinearLayout container, String hint) {
        EditText field = new EditText(this);
        field.setHint(hint);
        field.setSaveEnabled(false);
        field.setTextColor(TEXT);
        field.setHintTextColor(MUTED);
        container.addView(field);
        return field;
    }

    void action(String title, Runnable listener) { action(content, title, listener); }

    void action(LinearLayout parent, String title, Runnable listener) {
        TextView control = button(this, title, false, listener);
        LinearLayout.LayoutParams size = new LinearLayout.LayoutParams(-1, -2);
        size.topMargin = dp(this, 6);
        parent.addView(control, size);
    }

    LinearLayout actions() {
        return actions(content);
    }

    LinearLayout actions(LinearLayout parent) {
        LinearLayout row = new LinearLayout(this);
        LinearLayout.LayoutParams size = new LinearLayout.LayoutParams(-1, -2);
        size.topMargin = dp(this, 8);
        parent.addView(row, size);
        return row;
    }

    TextView action(LinearLayout row, String title, boolean primary, Runnable listener) {
        return addControl(row, button(this, title, primary, listener));
    }

    TextView iconAction(LinearLayout row, String glyph, String label, Runnable listener) {
        return addControl(row, iconButton(this, glyph, label, listener));
    }

    private TextView addControl(LinearLayout row, TextView control) {
        LinearLayout.LayoutParams size = new LinearLayout.LayoutParams(-2, -2);
        if (row.getChildCount() > 0) size.setMarginStart(dp(this, 8));
        row.addView(control, size);
        return control;
    }

    TextView label(String text) {
        TextView view = text(this, text, 16, TEXT, false);
        content.addView(view);
        return view;
    }

    TextView secondary(String value) {
        return secondary(content, value);
    }

    TextView secondary(LinearLayout parent, String value) {
        TextView label = text(this, value, 13, MUTED, false);
        parent.addView(label);
        return label;
    }

    LinearLayout content() { return content; }
    LinearLayout chrome() { return chrome; }
    LinearLayout footer() { return footer; }

    void documentScreen(String title, DocumentWebView preview, Runnable back, Runnable reopen) {
        screen(title, true);
        LinearLayout root = (LinearLayout) scroll.getParent();
        int index = root.indexOfChild(scroll);
        root.removeViewAt(index);
        root.addView(preview, index, new LinearLayout.LayoutParams(-1, 0, 1f));
        documentPreview = preview;
        documentBack = back;
        workspaceMenu(activeSelection, conversation::resume, () -> reopen);
        preview.open();
    }

    private void closeDocument() {
        documentBack = null;
        if (documentPreview == null) return;
        if (documentPreview.getParent() instanceof LinearLayout) {
            ((LinearLayout) documentPreview.getParent()).removeView(documentPreview);
        }
        documentPreview.close();
        documentPreview = null;
    }

    @Override protected void onDestroy() {
        closeDocument();
        sidebarBackChanged(false);
        super.onDestroy();
    }

    void screen(String title) {
        screen(title, false);
    }

    void screen(String title, boolean fixedThreadControls) {
        closeDocument();
        View focused = getCurrentFocus();
        if (focused instanceof EditText) {
            getSystemService(InputMethodManager.class).hideSoftInputFromWindow(focused.getWindowToken(), 0);
        }
        scroll = new ScrollView(this);
        readingAnchor = null;
        LinearLayout root = column(this);
        root.setBackgroundColor(BACKGROUND);
        content = column(this);
        content.setFocusableInTouchMode(true);
        int pad = dp(this, 16);
        footer = column(this);
        if (fixedThreadControls) {
            chrome = column(this);
            chrome.setBackgroundColor(CHROME);
            chrome.setPadding(pad, dp(this, 8), pad, dp(this, 8));
            content.setPadding(pad, 0, pad, dp(this, 8));
            footer.setPadding(pad, dp(this, 5), pad, dp(this, 5));
            footer.setBackgroundColor(PANEL);
            root.addView(chrome, -1, -2);
            ScrollView timeline = scroll;
            timeline.addOnLayoutChangeListener((view, l, t, r, b, oldL, oldT, oldR, oldB) -> {
                if (b - t != oldB - oldT) timeline.post(() -> revealReadingAnchor(timeline));
            });
            timeline.setOnTouchListener((view, event) -> {
                if (event.getActionMasked() == MotionEvent.ACTION_DOWN) readingAnchor = null;
                return false;
            });
        } else {
            chrome = content;
            content.setPadding(pad, pad, pad, pad);
        }
        scroll.addView(content);
        root.addView(scroll, new LinearLayout.LayoutParams(-1, 0, 1f));
        if (fixedThreadControls) root.addView(footer, -1, -2);
        SidebarHost shell = sidebar.host();
        sidebar.body(root);
        if (shell.getParent() == null) {
            if (Build.VERSION.SDK_INT >= 35) {
                shell.setOnApplyWindowInsetsListener((view, value) -> {
                    Insets bars = value.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.ime());
                    shell.setPadding(bars.left, bars.top, bars.right, bars.bottom);
                    return value;
                });
            }
            setContentView(shell);
        }
        styleSystemBars(getWindow());
        content.requestFocus();
        titleBar = line(this);
        chrome.addView(titleBar);
        TextView heading = text(this, title, 24, TEXT, true);
        if (Build.VERSION.SDK_INT >= 28) heading.setAccessibilityHeading(true);
        LinearLayout.LayoutParams titleSize = new LinearLayout.LayoutParams(0, -2, 1);
        titleSize.setMarginStart(dp(this, 6));
        titleBar.addView(heading, titleSize);
    }

    void styleSystemBars(Window window) {
        int background = BACKGROUND;
        if (Build.VERSION.SDK_INT < 35) {
            window.setStatusBarColor(background);
            window.setNavigationBarColor(Build.VERSION.SDK_INT >= 26 ? background : Color.BLACK);
        }
        if (Build.VERSION.SDK_INT >= 30) {
            WindowInsetsController controller = window.getDecorView().getWindowInsetsController();
            if (controller != null) {
                int mask = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS
                        | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
                controller.setSystemBarsAppearance(0, mask);
            }
        } else {
            int flags = View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR;
            if (Build.VERSION.SDK_INT >= 26) flags |= View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
            View decor = window.getDecorView();
            int appearance = decor.getSystemUiVisibility() & ~flags;
            decor.setSystemUiVisibility(appearance);
        }
    }

    int scrollPosition() { return scroll.getScrollY(); }

    void anchorMessage(View message) {
        readingAnchor = message;
        ScrollView timeline = scroll;
        timeline.post(() -> revealReadingAnchor(timeline));
    }

    private void revealReadingAnchor(ScrollView timeline) {
        if (timeline != scroll || readingAnchor == null || !readingAnchor.isLaidOut()) return;
        Rect message = new Rect(0, 0, readingAnchor.getWidth(), readingAnchor.getHeight());
        timeline.offsetDescendantRectToMyCoords(readingAnchor, message);
        int height = timeline.getHeight();
        int top = timeline.getScrollY();
        if (message.height() > height || message.top < top) {
            timeline.scrollTo(0, message.top);
        } else if (message.bottom > top + height) {
            timeline.scrollTo(0, message.bottom - height);
        }
    }

    void restoreScroll(int position) {
        if (position == 0) return;
        ScrollView current = scroll;
        current.post(() -> { if (scroll == current) current.scrollTo(0, position); });
    }
}
