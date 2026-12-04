package dev.remuda.dryfit;

import android.content.ActivityNotFoundException;
import android.content.Intent;
import android.graphics.Color;
import android.net.Uri;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.Toast;
import org.json.JSONException;
import org.json.JSONObject;
import java.io.ByteArrayInputStream;
import java.util.HashMap;
import java.util.Map;
import java.util.function.Consumer;

/** A reader for one Drive document. All resource reads remain in the paired workspace. */
final class DocumentWebView extends WebView {
    private final String page;
    private final Map<String, String> headers = new HashMap<>();

    DocumentWebView(MainActivity activity, JSONObject document, Consumer<String> openDrive)
            throws JSONException {
        super(activity);
        page = document.getString("url");
        headers.put("Content-Security-Policy", document.getString("policy"));
        headers.put("X-Content-Type-Options", "nosniff");
        headers.put("Cache-Control", "no-store");
        setBackgroundColor(Color.TRANSPARENT);
        getSettings().setAllowFileAccess(false);
        getSettings().setAllowContentAccess(false);
        getSettings().setJavaScriptEnabled(true);
        getSettings().setDomStorageEnabled(false);
        getSettings().setJavaScriptCanOpenWindowsAutomatically(false);
        getSettings().setBuiltInZoomControls(true);
        getSettings().setDisplayZoomControls(false);
        setWebViewClient(new WebViewClient() {
            @Override
            public WebResourceResponse shouldInterceptRequest(WebView view, WebResourceRequest request) {
                String method = request.getMethod();
                if (!method.equals("GET") && !method.equals("HEAD")) return response(null, "text/plain");
                String url = request.getUrl().toString();
                String[] type = new String[1];
                byte[] bytes = NativeWorkspace.documentResource(page, url, method.equals("HEAD"), type);
                return response(bytes, type[0]);
            }

            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                String route = NativeWorkspace.documentNavigation(page, request.getUrl().toString());
                if ("page".equals(route)) return false;
                if (request.isForMainFrame() && request.hasGesture() && route != null) {
                    if (route.startsWith("remuda://")) {
                        openDrive.accept(route);
                    } else if (route.startsWith("https://") || route.startsWith("http://")) {
                        try {
                            activity.startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse(route)));
                        } catch (ActivityNotFoundException unavailable) {
                            Toast.makeText(activity, "No browser can open this link", Toast.LENGTH_SHORT).show();
                        }
                    }
                }
                return true;
            }
        });
    }

    void open() { loadUrl(page); }

    void close() {
        stopLoading();
        NativeWorkspace.releaseDocument(page);
        destroy();
    }

    private WebResourceResponse response(byte[] bytes, String type) {
        if (bytes == null) {
            return new WebResourceResponse("text/plain", "UTF-8", 404, "Not Found",
                    headers, new ByteArrayInputStream(new byte[0]));
        }
        String mediaType = type.split(";", 2)[0];
        String encoding = mediaType.startsWith("text/") || mediaType.equals("application/javascript")
                ? "UTF-8" : null;
        return new WebResourceResponse(mediaType, encoding, 200, "OK",
                headers, new ByteArrayInputStream(bytes));
    }

}
