package dev.remuda.dryfit;

import org.json.JSONArray;
import org.json.JSONObject;

import android.widget.LinearLayout;
import android.widget.TextView;
import java.util.function.Consumer;

import static dev.remuda.dryfit.WorkspaceStyle.*;

/** Navigation for the shared, permission-scoped Drive. */
final class DriveView {
    private final MainActivity activity;

    DriveView(MainActivity activity) { this.activity = activity; }

    static final class Folder {
        static final Folder ROOT = new Folder(null, null, "Drive", null);
        final String directory, after, title;
        final Folder parent;

        private Folder(String directory, String after, String title, Folder parent) {
            this.directory = directory;
            this.after = after;
            this.title = title;
            this.parent = parent;
        }
    }

    void browse(LinearLayout rows, Folder folder, Consumer<Folder> navigate, Consumer<String> document) {
        LinearLayout toolbar = activity.actions(rows);
        if (folder.parent != null) {
            activity.iconAction(toolbar, "‹", "Up to " + folder.parent.title,
                    () -> navigate.accept(folder.parent));
        }
        toolbar.addView(text(activity, folder.title, 16, TEXT, true),
                new LinearLayout.LayoutParams(0, -2, 1));
        activity.iconAction(toolbar, "↻", "Refresh Drive", () -> navigate.accept(folder));
        TextView status = text(activity, "Loading Drive…", 14, MUTED, false);
        rows.addView(status);
        activity.background(() -> (JSONObject) activity.command(new JSONObject()
                .put("kind", "drive").put("directory", folder.directory).put("after", folder.after)), listing -> {
            if (!rows.isAttachedToWindow()) return;
            JSONArray entries = listing.getJSONArray("entries");
            if (entries.length() == 0) status.setText("This folder is empty");
            else rows.removeView(status);
            for (int index = 0; index < entries.length(); index++) {
                JSONObject entry = entries.getJSONObject(index);
                String name = entry.getString("name");
                String uri = entry.getString("uri");
                if (entry.getBoolean("is_directory")) {
                    activity.action(rows, name + "/", () ->
                            navigate.accept(new Folder(uri, null, name, folder)));
                } else {
                    activity.action(rows, name, () -> document.accept(uri));
                }
            }
            if (!listing.isNull("next")) {
                String next = listing.getString("next");
                activity.action(rows, "Next page", () ->
                        navigate.accept(new Folder(folder.directory, next, folder.title, folder)));
            }
        }, () -> {
            if (!rows.isAttachedToWindow()) return;
            status.setText("The shared Drive is unavailable. Check the connection and share access.");
        });
    }

    void document(String uri, String backLabel, Runnable back) {
        activity.run("Opening document…", () -> {
            try {
                return (JSONObject) activity.command(new JSONObject()
                        .put("kind", "document").put("uri", uri));
            } catch (MainActivity.WorkspaceFailure failure) {
                return new JSONObject().put("error", failure.getMessage());
            }
        }, document -> {
            if (document.has("error")) {
                documentUnavailable(uri, backLabel, back, document.getString("error"));
                return;
            }
            DocumentWebView preview = new DocumentWebView(activity, document,
                    destination -> document(destination, "Back to document",
                            () -> document(uri, backLabel, back)));
            activity.documentScreen(document.getString("title"), preview, back,
                    () -> document(uri, backLabel, back));
            activity.action(activity.actions(activity.chrome()), backLabel, false, back);
        }, () -> documentUnavailable(uri, backLabel, back, "Could not open this document."));
    }

    private void documentUnavailable(String uri, String backLabel, Runnable back, String message) {
        activity.screen("Document unavailable");
        activity.action(activity.actions(), backLabel, false, back);
        activity.label(message);
        activity.action("Retry document", () -> document(uri, backLabel, back));
    }
}
