package dev.remuda.dryfit;

import android.app.Dialog;
import android.os.SystemClock;
import android.view.Gravity;
import android.view.View;
import android.view.Window;
import android.view.WindowManager;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.util.HashMap;
import java.util.HashSet;
import java.util.Map;
import java.util.Set;

import dev.remuda.dryfit.MainActivity.Selection;
import static dev.remuda.dryfit.WorkspaceStyle.*;

/** Session navigation over the authenticated catalog. The active view stays mounted. */
final class SessionDrawer {
    interface Pick { void session(Selection selection); }

    private final MainActivity activity;
    private final Pick select;
    private final Set<String> expanded = new HashSet<>();
    private final Map<String, HealthSample> healthSamples = new HashMap<>();

    SessionDrawer(MainActivity activity, Pick select) {
        this.activity = activity;
        this.select = select;
    }

    void open(Selection current, Runnable returnToWorkspace) {
        Dialog dialog = new Dialog(activity);
        ScrollView scroll = new ScrollView(activity);
        LinearLayout rows = column();
        int padding = dip(14);
        rows.setPadding(padding, padding, padding, padding);
        rows.setBackgroundColor(CHROME);
        scroll.setFillViewport(true);
        scroll.addView(rows);
        LinearLayout bar = line(activity);
        rows.addView(bar);
        bar.addView(text(activity, "Sessions", 22, TEXT, true), new LinearLayout.LayoutParams(0, -2, 1));
        bar.addView(iconButton(activity, "×", "Close", dialog::dismiss));
        action(rows, "Drive", () -> {
            dialog.dismiss();
            new DriveView(activity).open(returnToWorkspace);
        });
        dialog.setContentView(scroll);
        dialog.show();
        Window window = dialog.getWindow();
        if (window != null) {
            activity.styleSystemBars(window);
            int available = activity.getResources().getDisplayMetrics().widthPixels;
            window.setLayout(Math.min(dip(350), available * 86 / 100),
                    WindowManager.LayoutParams.MATCH_PARENT);
            window.setGravity(Gravity.START | Gravity.TOP);
            window.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_HIDDEN);
        }
        TextView status = label(rows, "Loading sessions…");
        activity.background(activity::catalog, nodes -> {
            if (!dialog.isShowing()) return;
            rows.removeView(status);
            populate(rows, nodes, current, selection -> {
                dialog.dismiss();
                select.session(selection);
            });
        }, () -> {
            if (dialog.isShowing()) status.setText("Cluster temporarily unavailable");
        });
    }

    void populate(LinearLayout rows, JSONArray nodes, Selection current, Pick pick) throws JSONException {
        if (nodes.length() == 0) label(rows, "No cluster nodes");
        for (int i = 0; i < nodes.length(); i++) {
            node(rows, nodes.getJSONObject(i), current, pick);
        }
    }

    private void node(LinearLayout rows, JSONObject node, Selection current, Pick pick) throws JSONException {
        String fingerprint = node.getString("fingerprint");
        String name = node.getString("label");
        JSONArray sessions = node.optJSONArray("sessions");
        LinearLayout details = column();
        boolean open = expanded.contains(fingerprint) || (current != null && current.node.equals(fingerprint));
        details.setVisibility(open ? View.VISIBLE : View.GONE);
        TextView disclosure = action(rows, nodeTitle(name, open, sessions != null), () -> {});
        describe(disclosure, name + (sessions == null ? " · Unavailable" : " · Online"));
        disclosure.setOnClickListener(view -> {
            boolean next = details.getVisibility() != View.VISIBLE;
            if (next) expanded.add(fingerprint);
            else expanded.remove(fingerprint);
            details.setVisibility(next ? View.VISIBLE : View.GONE);
            disclosure.setText(nodeTitle(name, next, sessions != null));
        });
        rows.addView(details);
        details.setPadding(dip(14), 0, 0, dip(4));
        TextView status = text(activity, "", 14, MUTED, false);
        action(details, "Node health", () -> health(status, fingerprint));
        details.addView(status);
        status.setVisibility(View.GONE);
        if (sessions == null) return;
        int visible = 0;
        for (int i = 0; i < sessions.length(); i++) {
            JSONObject entry = sessions.getJSONObject(i);
            String instance = entry.optString("instance_id", "");
            if (instance.isEmpty() || !entry.optBoolean("alive")
                    || entry.optBoolean("unavailable")) continue;
            visible++;
            String sessionName = entry.getString("name");
            Selection session = new Selection(fingerprint, name, sessionName, instance);
            TextView row = action(details, sessionName, () -> pick.session(session));
            if (session.equals(current)) {
                row.setBackground(box(activity, OUTBOUND, BLUE_EDGE, 8));
                row.setSelected(true);
                describe(row, sessionName + " · Selected");
            }
        }
        if (visible == 0) label(details, "No connected sessions");
    }

    private static String nodeTitle(String name, boolean open, boolean online) {
        return (open ? "▾  " : "▸  ") + name + (online ? "" : " · Unavailable");
    }

    private void health(TextView status, String node) {
        status.setText("Loading node health…");
        status.setVisibility(View.VISIBLE);
        sampleHealth(status, node, true);
    }

    private void sampleHealth(TextView status, String node, boolean retry) {
        activity.background(() -> activity.command(new JSONObject()
                .put("kind", "node_status").put("node", node)), value -> {
            if (value instanceof JSONObject) {
                HealthSample sample = new HealthSample((JSONObject) value);
                healthSamples.put(node, sample);
                status.setText(sample.label(false));
            } else if (retry) {
                status.postDelayed(() -> {
                    if (status.isAttachedToWindow()) sampleHealth(status, node, false);
                }, 900);
            } else showLastSample(status, node);
        }, () -> showLastSample(status, node));
    }

    private void showLastSample(TextView status, String node) {
        HealthSample last = healthSamples.get(node);
        status.setText(last == null ? "Node health unavailable" : last.label(true));
    }

    private static final class HealthSample {
        final String summary;
        final long observedAt;

        HealthSample(JSONObject status) {
            summary = healthSummary(status);
            observedAt = SystemClock.elapsedRealtime() - status.optLong("age_ms");
        }

        String label(boolean stale) {
            long age = Math.max(0, SystemClock.elapsedRealtime() - observedAt) / 1000;
            if (stale) return summary + "\nLast known · " + (age < 60 ? "<1 min ago" : (age / 60) + " min ago");
            return summary;
        }
    }

    private static String healthSummary(JSONObject status) {
        StringBuilder lines = new StringBuilder();
        if (!status.isNull("cpu_percent")) {
            lines.append("CPU ").append(status.optInt("cpu_percent")).append("%\n");
        }
        usage(lines, "Memory", status.optJSONObject("memory"));
        usage(lines, "Disk", status.optJSONObject("system_disk"));
        add(lines, "Daemon", status.optString("daemon_version", ""));
        add(lines, "CLI", status.optString("cli_version", ""));
        if (status.optBoolean("host_inventory_in_temp")) lines.append("Temporary host inventory\n");
        if (status.optBoolean("host_sockets_in_temp")) lines.append("Temporary host sockets\n");
        return lines.length() == 0 ? "Node reachable" : lines.toString().trim();
    }

    private static void usage(StringBuilder lines, String name, JSONObject usage) {
        if (usage == null || usage.optLong("total_bytes") <= 0) return;
        int percent = (int) Math.round(100.0 * usage.optLong("used_bytes") / usage.optLong("total_bytes"));
        add(lines, name, percent + "%");
    }

    private static void add(StringBuilder lines, String label, String value) {
        if (!value.isEmpty()) lines.append(label).append(' ').append(value).append('\n');
    }

    private int dip(int n) { return Math.round(n * activity.getResources().getDisplayMetrics().density); }

    private LinearLayout column() {
        LinearLayout view = new LinearLayout(activity);
        view.setOrientation(LinearLayout.VERTICAL);
        return view;
    }

    private TextView action(LinearLayout view, String title, Runnable handler) {
        TextView button = button(activity, title, false, handler);
        button.setGravity(Gravity.START | Gravity.CENTER_VERTICAL);
        LinearLayout.LayoutParams size = new LinearLayout.LayoutParams(-1, -2);
        size.topMargin = dip(5);
        view.addView(button, size);
        return button;
    }

    private TextView label(LinearLayout view, String text) {
        TextView label = text(activity, text, 16, TEXT, false);
        view.addView(label);
        return label;
    }
}
