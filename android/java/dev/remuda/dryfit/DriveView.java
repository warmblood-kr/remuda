package dev.remuda.dryfit;

import org.json.JSONArray;
import org.json.JSONObject;

import android.widget.LinearLayout;

import static dev.remuda.dryfit.WorkspaceStyle.*;

/** Navigation for the shared, permission-scoped Drive. */
final class DriveView {
    private final MainActivity activity;

    DriveView(MainActivity activity) { this.activity = activity; }

    void open(Runnable back) { browse(null, null, "Drive", back); }

    private void browse(String directory, String after, String title, Runnable back) {
        Runnable refresh = () -> browse(directory, after, title, back);
        activity.run("Loading Drive…", () -> (JSONObject) activity.command(new JSONObject()
                .put("kind", "drive").put("directory", directory).put("after", after)), listing -> {
            activity.screen(title);
            LinearLayout toolbar = activity.actions();
            activity.action(toolbar, "Back", false, back);
            activity.iconAction(toolbar, "↻", "Refresh Drive", refresh);
            JSONArray entries = listing.getJSONArray("entries");
            if (entries.length() == 0) activity.label("This folder is empty");
            for (int index = 0; index < entries.length(); index++) {
                JSONObject entry = entries.getJSONObject(index);
                String name = entry.getString("name");
                String uri = entry.getString("uri");
                if (entry.getBoolean("is_directory")) {
                    activity.action(name + "/", () -> browse(uri, null, name, refresh));
                } else {
                    activity.action(name, () -> document(uri, "Back to Drive", refresh));
                }
            }
            if (!listing.isNull("next")) {
                String next = listing.getString("next");
                activity.action("Next page", () -> browse(directory, next, title, refresh));
            }
        }, () -> {
            activity.screen(title);
            activity.action("Back", back);
            activity.action("Retry Drive", refresh);
            activity.label("The shared Drive is unavailable. Check the connection and share access.");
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
            activity.documentScreen(document.getString("title"), preview);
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
