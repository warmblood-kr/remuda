package dev.remuda.dryfit;

import android.view.View;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import org.json.JSONArray;

import java.util.function.Supplier;

import dev.remuda.dryfit.MainActivity.Selection;
import static dev.remuda.dryfit.WorkspaceStyle.*;

/** Sessions and Drive share the workspace's retained sidebar content. */
final class WorkspaceSidebar {
    private final MainActivity activity;
    private final SessionDrawer sessions;
    private final DriveView drive;
    private final SidebarHost host;
    private final ScrollView sessionScroll, driveScroll;
    private final LinearLayout sessionRows, driveRows;
    private final TextView sessionTab, driveTab;
    private TextView trigger;
    private Selection selection;
    private SessionDrawer.Pick pick;
    private Supplier<Runnable> captureReturn;
    private DriveView.Folder folder = DriveView.Folder.ROOT;
    private JSONArray catalog;
    private boolean driveActive, dirtySessions = true, dirtyDrive = true;

    WorkspaceSidebar(MainActivity activity) {
        this.activity = activity;
        sessions = new SessionDrawer(activity);
        drive = new DriveView(activity);
        LinearLayout panel = column(activity);
        panel.setBackgroundColor(CHROME);
        panel.setFocusableInTouchMode(true);
        int padding = dp(activity, 14);
        panel.setPadding(padding, padding, padding, 0);
        LinearLayout heading = line(activity);
        panel.addView(heading);
        heading.addView(text(activity, "Workspace", 20, TEXT, true), new LinearLayout.LayoutParams(0, -2, 1));
        heading.addView(iconButton(activity, "×", "Close sidebar", this::hide));
        LinearLayout tabs = activity.actions(panel);
        sessionTab = button(activity, "Sessions", false, () -> selectTab(false));
        driveTab = button(activity, "Drive", false, () -> selectTab(true));
        tabs.addView(sessionTab, new LinearLayout.LayoutParams(0, -2, 1));
        tabs.addView(driveTab, new LinearLayout.LayoutParams(0, -2, 1));
        sessionRows = column(activity);
        driveRows = column(activity);
        sessionScroll = scroll(panel, sessionRows);
        driveScroll = scroll(panel, driveRows);
        host = new SidebarHost(activity, panel, this::visibilityChanged);
        updateTabs();
    }

    private ScrollView scroll(LinearLayout panel, LinearLayout rows) {
        ScrollView result = new ScrollView(activity);
        result.setFillViewport(true);
        result.addView(rows);
        panel.addView(result, new LinearLayout.LayoutParams(-1, 0, 1));
        return result;
    }

    SidebarHost host() { return host; }

    void body(View view) {
        trigger = null;
        activity.sidebarBackChanged(false);
        host.body(view);
    }

    void reset() {
        folder = DriveView.Folder.ROOT;
        selection = null;
        sessions.reset();
        catalog = null;
        dirtySessions = dirtyDrive = true;
        driveActive = false;
        sessionScroll.scrollTo(0, 0);
        driveScroll.scrollTo(0, 0);
        host.reset();
    }

    void renderMenu(LinearLayout parent, Selection current, SessionDrawer.Pick pick,
                    Supplier<Runnable> captureReturn) {
        if (!java.util.Objects.equals(selection, current)) dirtySessions = true;
        selection = current;
        this.pick = pick;
        this.captureReturn = captureReturn;
        trigger = iconButton(activity, "☰", "Sessions & Drive", host::toggle);
        parent.addView(trigger, 0);
        host.navigation(true);
    }

    void catalog(JSONArray nodes) {
        catalog = nodes;
        dirtySessions = true;
    }

    void show() { host.show(true); }
    private void hide() { host.show(false); }

    boolean back() {
        if (!host.isOpen()) return false;
        hide();
        return true;
    }

    private void visibilityChanged() {
        if (trigger == null) return;
        trigger.setSelected(host.isOpen());
        activity.sidebarBackChanged(host.isOpen());
        if (host.isOpen()) loadActiveTab();
    }

    private void selectTab(boolean drive) {
        driveActive = drive;
        updateTabs();
        loadActiveTab();
    }

    private void updateTabs() {
        tabState(sessionTab, !driveActive);
        tabState(driveTab, driveActive);
        sessionScroll.setVisibility(driveActive ? View.GONE : View.VISIBLE);
        driveScroll.setVisibility(driveActive ? View.VISIBLE : View.GONE);
    }

    private void tabState(TextView tab, boolean selected) {
        tab.setSelected(selected);
        tab.setTextColor(selected ? MINT : TEXT);
    }

    private void loadActiveTab() {
        if (driveActive && dirtyDrive) showFolder(folder);
        if (!driveActive && dirtySessions) showSessions();
    }

    private void showSessions() {
        dirtySessions = false;
        int position = sessionScroll.getScrollY();
        sessionRows.removeAllViews();
        LinearLayout tools = activity.actions(sessionRows);
        activity.iconAction(tools, "↻", "Refresh sessions", () -> {
            catalog = null;
            showSessions();
        });
        if (catalog == null) {
            TextView loading = activity.secondary(sessionRows, "Loading sessions…");
            activity.background(activity::catalog, nodes -> {
                if (loading.getParent() != sessionRows) return;
                catalog = nodes;
                showSessions();
            }, () -> {
                if (loading.getParent() == sessionRows) loading.setText("Cluster temporarily unavailable");
            });
        } else {
            try {
                sessions.populate(sessionRows, catalog, selection, this::chooseSession);
            } catch (org.json.JSONException error) {
                activity.secondary(sessionRows, "Could not display the session list.");
            }
        }
        sessionScroll.post(() -> sessionScroll.scrollTo(0, position));
    }

    private void chooseSession(Selection next) {
        host.dismissForSelection();
        if (!next.equals(selection)) pick.session(next);
    }

    private void showFolder(DriveView.Folder next) {
        dirtyDrive = false;
        if (folder != next) driveScroll.scrollTo(0, 0);
        folder = next;
        driveRows.removeAllViews();
        LinearLayout rows = column(activity);
        driveRows.addView(rows);
        drive.browse(rows, next, this::showFolder, this::openDocument);
    }

    private void openDocument(String uri) {
        Runnable back = captureReturn.get();
        host.dismissForSelection();
        drive.document(uri, "Back to workspace", back);
    }
}
