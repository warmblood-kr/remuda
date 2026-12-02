package dev.remuda.dryfit;

import android.content.Context;
import android.content.res.ColorStateList;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.RippleDrawable;
import android.os.Build;
import android.view.Gravity;
import android.view.View;
import android.widget.LinearLayout;
import android.widget.TextView;

/** Shared presentation for the Android workspace's compact controls and reading surfaces. */
final class WorkspaceStyle {
    static final int BACKGROUND = 0xff171719;
    static final int PANEL = 0xff202022;
    static final int SURFACE = 0xff28282b;
    static final int BORDER = 0xff3b3b40;
    static final int CHROME = 0xff1d2530;
    static final int OUTBOUND = 0xff273748;
    static final int BLUE_EDGE = 0xff495b70;
    static final int TEXT = 0xffefeff1;
    static final int MUTED = 0xffb0b0b7;
    static final int MINT = 0xffbce9a8;

    private WorkspaceStyle() {}

    static int dp(Context context, int value) {
        return Math.round(context.getResources().getDisplayMetrics().density * value);
    }

    static GradientDrawable box(Context context, int background, int border, int radius) {
        GradientDrawable box = new GradientDrawable();
        box.setColor(background);
        if (border != 0) box.setStroke(dp(context, 1), border);
        box.setCornerRadius(dp(context, radius));
        return box;
    }

    static TextView text(Context context, String value, int sp, int color, boolean bold) {
        TextView view = new TextView(context);
        view.setText(value);
        view.setTextSize(sp);
        view.setTextColor(color);
        if (bold) view.setTypeface(Typeface.DEFAULT_BOLD);
        return view;
    }

    static TextView button(Context context, String title, boolean primary, Runnable onClick) {
        TextView view = new android.widget.Button(context);
        view.setText(title);
        view.setAllCaps(false);
        view.setTextSize(14);
        view.setTypeface(Typeface.DEFAULT_BOLD);
        view.setTextColor(primary ? BACKGROUND : TEXT);
        view.setMinHeight(dp(context, 48));
        view.setMinimumWidth(0);
        view.setPadding(dp(context, 11), 0, dp(context, 11), 0);
        view.setBackground(new RippleDrawable(ColorStateList.valueOf(0x33c9c9cf),
                box(context, primary ? MINT : SURFACE, primary ? 0 : BORDER, 8), null));
        view.setOnClickListener(unused -> onClick.run());
        return view;
    }

    static TextView iconButton(Context context, String glyph, String label, Runnable onClick) {
        TextView control = button(context, glyph, false, onClick);
        control.setMinWidth(dp(context, 48));
        control.setTextSize(20);
        describe(control, label);
        return control;
    }

    static View unreadDot(Context context) {
        View dot = new View(context);
        dot.setBackground(box(context, MINT, 0, 4));
        dot.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        return dot;
    }

    static void addUnreadDot(LinearLayout row) {
        Context context = row.getContext();
        LinearLayout.LayoutParams size = new LinearLayout.LayoutParams(dp(context, 7), dp(context, 7));
        size.setMarginEnd(dp(context, 7));
        row.addView(unreadDot(context), size);
    }

    static void describe(View view, String label) {
        view.setContentDescription(label);
        if (Build.VERSION.SDK_INT >= 26) view.setTooltipText(label);
    }

    static LinearLayout line(Context context) {
        LinearLayout row = new LinearLayout(context);
        row.setGravity(Gravity.CENTER_VERTICAL);
        return row;
    }

    static void space(LinearLayout column, int height) {
        View gap = new View(column.getContext());
        column.addView(gap, -1, dp(column.getContext(), height));
    }

    static LinearLayout column(Context context) {
        LinearLayout column = new LinearLayout(context);
        column.setOrientation(LinearLayout.VERTICAL);
        return column;
    }
}
