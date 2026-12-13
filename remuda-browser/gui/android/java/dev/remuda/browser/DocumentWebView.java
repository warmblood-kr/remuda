package dev.remuda.browser;

import android.app.Activity;
import android.graphics.Color;
import android.net.Uri;
import android.view.View;
import android.view.ViewGroup;
import android.webkit.CookieManager;
import android.webkit.JavascriptInterface;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;

import java.io.ByteArrayInputStream;
import java.util.HashMap;
import java.util.Map;

/** A document surface whose URL and resource policy are supplied by the Browser. */
final class DocumentWebView extends WebView {
    private final long id;
    private final String page;
    private final Map<String, String> headers = new HashMap<>();
    private boolean failed;

    DocumentWebView(Activity activity, long id, String page, String policy, String interactions,
                    boolean diagram, boolean externalAssets) {
        super(activity);
        this.id = id;
        this.page = page;
        headers.put("Content-Security-Policy", policy);
        headers.put("X-Content-Type-Options", "nosniff");
        headers.put("Cache-Control", "no-store");
        headers.put("X-DNS-Prefetch-Control", "off");
        headers.put("Referrer-Policy", "no-referrer");
        setVisibility(View.GONE);
        setBackgroundColor(Color.TRANSPARENT);
        getSettings().setAllowFileAccess(false);
        getSettings().setAllowContentAccess(false);
        CookieManager.getInstance().setAcceptThirdPartyCookies(this, false);
        // The response CSP governs document scripts. The viewer injects its own
        // interactions even for script-free Markdown.
        getSettings().setJavaScriptEnabled(true);
        if (diagram) {
            // Only app-generated diagram pages have this one-way bridge.
            addJavascriptInterface(new DiagramResult(), "remudaDiagram");
        }
        getSettings().setDomStorageEnabled(false);
        getSettings().setJavaScriptCanOpenWindowsAutomatically(false);
        getSettings().setBuiltInZoomControls(true);
        getSettings().setDisplayZoomControls(false);
        setWebViewClient(new WebViewClient() {
            @Override public WebResourceResponse shouldInterceptRequest(
                    WebView view, WebResourceRequest request) {
                String method = request.getMethod();
                if (!method.equals("GET") && !method.equals("HEAD")) return response(null, null);
                Uri url = request.getUrl();
                String host = url.getHost();
                if (externalAssets && !request.isForMainFrame() && "https".equals(url.getScheme())
                        && host != null && !host.endsWith(".invalid") && url.getUserInfo() == null) {
                    // Let the WebView apply CSP and fetch network subresources itself.
                    return null;
                }
                String[] type = new String[1];
                byte[] bytes = nativeResource(id, url.toString(), method.equals("HEAD"), type);
                return response(bytes, type[0]);
            }

            @Override public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                return !nativeNavigate(id, request.getUrl().toString(),
                        request.isForMainFrame() && request.hasGesture());
            }

            @Override public void onReceivedError(WebView view, WebResourceRequest request,
                    WebResourceError error) {
                if (request.isForMainFrame()) failed = true;
            }

            @Override public void onPageFinished(WebView view, String url) {
                if (!failed && page.equals(url)) {
                    view.evaluateJavascript(interactions, null);
                    nativeLoaded(id, url);
                }
            }
        });
    }

    private final class DiagramResult {
        @JavascriptInterface
        public void submit(String result) {
            nativeDiagramResult(id, result);
        }
    }

    private static native void nativeDiagramResult(long id, String result);

    void open(Activity activity) {
        activity.addContentView(this, new FrameLayout.LayoutParams(0, 0));
        loadUrl(page);
    }

    void frame(float x, float y, float width, float height) {
        float density = getResources().getDisplayMetrics().density;
        FrameLayout.LayoutParams params = new FrameLayout.LayoutParams(
                Math.round(width * density), Math.round(height * density));
        params.leftMargin = Math.round(x * density);
        params.topMargin = Math.round(y * density);
        setLayoutParams(params);
        setVisibility(View.VISIBLE);
    }

    void close() {
        stopLoading();
        if (getParent() instanceof ViewGroup) ((ViewGroup) getParent()).removeView(this);
        destroy();
    }

    private WebResourceResponse response(byte[] bytes, String type) {
        if (bytes == null || type == null) {
            return new WebResourceResponse("text/plain", "UTF-8", 404, "Not Found",
                    headers, new ByteArrayInputStream(new byte[0]));
        }
        String mime = type.split(";", 2)[0];
        String encoding = mime.startsWith("text/") || mime.equals("application/javascript")
                ? "UTF-8" : null;
        return new WebResourceResponse(mime, encoding, 200, "OK",
                headers, new ByteArrayInputStream(bytes));
    }

    private static native byte[] nativeResource(long id, String url, boolean head, String[] mime);
    private static native boolean nativeNavigate(long id, String url, boolean gesture);
    private static native void nativeLoaded(long id, String url);
}
