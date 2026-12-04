package dev.remuda.dryfit;

import android.animation.ValueAnimator;
import android.content.Context;
import android.graphics.Color;
import android.os.Build;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewConfiguration;
import android.view.ViewGroup;
import android.view.WindowInsets;
import android.view.animation.DecelerateInterpolator;
import android.view.inputmethod.InputMethodManager;
import android.widget.EditText;

import static dev.remuda.dryfit.WorkspaceStyle.dp;

/** Lays out and animates navigation without replacing the active content. */
final class SidebarHost extends ViewGroup {
    private final View shade, sidebar;
    private final int touchSlop;
    private final Runnable changed;
    private View body;
    private View previousFocus;
    private boolean available, open, docked, watching, dragging, dragFromOpen, modal;
    private int sidebarWidth, width;
    private float progress, downX, downY, downProgress;
    private ValueAnimator motion;

    SidebarHost(Context context, View sidebar, Runnable changed) {
        super(context);
        this.sidebar = sidebar;
        this.changed = changed;
        touchSlop = ViewConfiguration.get(context).getScaledTouchSlop();
        shade = new View(context);
        shade.setBackgroundColor(Color.BLACK);
        shade.setOnClickListener(unused -> show(false));
        WorkspaceStyle.describe(shade, "Dismiss sidebar");
        addView(shade);
        addView(sidebar);
        setClipChildren(true);
        updatePresentation();
    }

    void body(View next) {
        if (body != null) removeView(body);
        body = next;
        previousFocus = null;
        watching = dragging = false;
        addView(next, 0);
        navigation(false);
    }

    void navigation(boolean available) {
        this.available = available;
        if (!available) {
            cancelMotion();
            commitProgress(0f);
        } else {
            commitProgress(open ? 1f : 0f);
        }
    }

    void reset() {
        open = false;
        navigation(false);
    }

    boolean isOpen() { return available && (open || progress > 0f); }

    void toggle() { show(!open); }

    void dismissForSelection() {
        if (width < dp(getContext(), 800)) show(false);
    }

    void show(boolean target) {
        if (!available) return;
        if (target && progress == 0f) previousFocus = findFocus();
        open = target;
        changed.run();
        animateTo(target ? 1f : 0f);
    }

    private void animateTo(float target) {
        cancelMotion();
        if (progress == target || (Build.VERSION.SDK_INT >= 26 && !ValueAnimator.areAnimatorsEnabled())) {
            commitProgress(target);
            return;
        }
        motion = ValueAnimator.ofFloat(progress, target);
        motion.setDuration(190);
        motion.setInterpolator(new DecelerateInterpolator());
        motion.addUpdateListener(animator -> commitProgress((float) animator.getAnimatedValue()));
        motion.start();
    }

    private void cancelMotion() {
        if (motion == null) return;
        motion.cancel();
        motion = null;
    }

    private void commitProgress(float next) {
        progress = next;
        updatePresentation();
        if (progress == 1f && modal && !sidebar.hasFocus()) sidebar.requestFocus();
        if (progress == 0f && previousFocus != null) {
            if (previousFocus.isAttachedToWindow()) previousFocus.requestFocus();
            previousFocus = null;
        }
        changed.run();
    }

    private void updatePresentation() {
        boolean visible = available && progress > 0f;
        boolean canDock = width >= dp(getContext(), 800);
        boolean nextDocked = available && canDock && (!dragging && progress == 1f || docked && visible);
        if (nextDocked != docked) {
            docked = nextDocked;
            requestLayout();
        }
        sidebar.setVisibility(visible ? VISIBLE : INVISIBLE);
        sidebar.setTranslationX((progress - 1f) * sidebarWidth);
        boolean nextModal = visible && !canDock;
        shade.setVisibility(nextModal ? VISIBLE : INVISIBLE);
        shade.setAlpha(progress * .42f);
        if (modal != nextModal || (body != null && !available)) {
            modal = nextModal;
            if (modal && previousFocus instanceof EditText) {
                getContext().getSystemService(InputMethodManager.class)
                        .hideSoftInputFromWindow(previousFocus.getWindowToken(), 0);
            }
            if (body != null) body.setImportantForAccessibility(modal
                    ? IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
                    : IMPORTANT_FOR_ACCESSIBILITY_AUTO);
        }
    }

    @Override protected void onMeasure(int widthSpec, int heightSpec) {
        int measuredWidth = MeasureSpec.getSize(widthSpec);
        int measuredHeight = MeasureSpec.getSize(heightSpec);
        setMeasuredDimension(measuredWidth, measuredHeight);
        width = Math.max(0, measuredWidth - getPaddingLeft() - getPaddingRight());
        int height = Math.max(0, measuredHeight - getPaddingTop() - getPaddingBottom());
        sidebarWidth = width < dp(getContext(), 600) ? width : Math.min(dp(getContext(), 340), width);
        updatePresentation();
        int fixedHeight = MeasureSpec.makeMeasureSpec(height, MeasureSpec.EXACTLY);
        sidebar.measure(MeasureSpec.makeMeasureSpec(sidebarWidth, MeasureSpec.EXACTLY), fixedHeight);
        shade.measure(MeasureSpec.makeMeasureSpec(width, MeasureSpec.EXACTLY), fixedHeight);
        if (body != null) {
            body.measure(MeasureSpec.makeMeasureSpec(width - (docked ? sidebarWidth : 0),
                    MeasureSpec.EXACTLY), fixedHeight);
        }
    }

    @Override protected void onLayout(boolean changed, int left, int top, int right, int bottom) {
        int x = getPaddingLeft(), y = getPaddingTop();
        int height = bottom - top - y - getPaddingBottom();
        shade.layout(x, y, x + width, y + height);
        sidebar.layout(x, y, x + sidebarWidth, y + height);
        if (body != null) body.layout(x + (docked ? sidebarWidth : 0), y, x + width, y + height);
    }

    @Override public boolean onInterceptTouchEvent(MotionEvent event) {
        if (!available) return false;
        switch (event.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                downX = event.getX();
                downY = event.getY();
                downProgress = progress;
                dragFromOpen = open;
                watching = open ? downX - getPaddingLeft() < sidebarWidth : insideLeadingEdge(downX);
                return false;
            case MotionEvent.ACTION_MOVE:
                if (watching) {
                    float x = event.getX() - downX;
                    float y = Math.abs(event.getY() - downY);
                    if (y > touchSlop && y >= Math.abs(x)) watching = false;
                    if (Math.abs(x) > Math.max(touchSlop, y * 1.25f)
                            && (dragFromOpen ? x < 0 : x > 0)) {
                        cancelMotion();
                        if (!dragFromOpen) previousFocus = findFocus();
                        dragging = true;
                        trackDrag(x);
                        return true;
                    }
                }
                return false;
            default:
                watching = false;
                return false;
        }
    }

    @Override public boolean onTouchEvent(MotionEvent event) {
        if (!dragging) return false;
        float distance = event.getX() - downX;
        switch (event.getActionMasked()) {
            case MotionEvent.ACTION_MOVE:
                trackDrag(distance);
                break;
            case MotionEvent.ACTION_UP:
                dragging = false;
                watching = false;
                float threshold = Math.min(sidebarWidth / 3f, dp(getContext(), 108));
                float traveled = dragFromOpen ? -distance : distance;
                show(traveled >= threshold ? !dragFromOpen : dragFromOpen);
                break;
            case MotionEvent.ACTION_CANCEL:
                dragging = false;
                watching = false;
                show(dragFromOpen);
                break;
            default:
                break;
        }
        return true;
    }

    private void trackDrag(float distance) {
        float offset = distance / Math.max(1, sidebarWidth);
        commitProgress(Math.min(1f, Math.max(0f, downProgress + offset)));
    }

    private boolean insideLeadingEdge(float x) {
        WindowInsets insets = getRootWindowInsets();
        int systemEdge = Build.VERSION.SDK_INT >= 29 && insets != null ? insets.getSystemGestureInsets().left : 0;
        int minimum = Math.max(dp(getContext(), 20), systemEdge);
        return x >= minimum && x - getPaddingLeft() <= dp(getContext(), 72);
    }
}
