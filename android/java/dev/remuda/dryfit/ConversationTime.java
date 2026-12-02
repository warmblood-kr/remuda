package dev.remuda.dryfit;

import java.util.regex.Matcher;
import java.util.regex.Pattern;

/** Short display labels for the mailbox's RFC 3339 timestamps. */
final class ConversationTime {
    private static final Pattern TIME = Pattern.compile(
            "^(\\d{4}-\\d{2}-\\d{2})[T ]([0-2]\\d:[0-5]\\d)(?::[0-5]\\d(?:\\.\\d+)?)?(?:Z|[+-]\\d{2}:?\\d{2})?$");

    private ConversationTime() {}

    static String minute(String timestamp) {
        Matcher match = TIME.matcher(timestamp);
        return match.matches() ? match.group(2) : "";
    }

    static String day(String timestamp) {
        Matcher match = TIME.matcher(timestamp);
        return match.matches() ? match.group(1) : "";
    }
}
