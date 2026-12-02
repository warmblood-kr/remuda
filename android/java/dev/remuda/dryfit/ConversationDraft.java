package dev.remuda.dryfit;

/** One local draft. A failed submit keeps the immutable request for an explicit retry. */
final class ConversationDraft {
    static final class Submission {
        final String id, text, subject;

        private Submission(String id, String text, String subject) {
            this.id = id;
            this.text = text;
            this.subject = subject;
        }
    }

    private String text = "";
    private String subject = "";
    private Submission pending;
    private boolean rejected;

    synchronized String text() { return text; }
    synchronized String subject() { return subject; }

    synchronized void edit(String updated) {
        if (editable() && !text.equals(updated)) {
            pending = null;
            text = updated;
            rejected = false;
        }
    }

    synchronized void editSubject(String updated) {
        if (editable() && !subject.equals(updated)) {
            pending = null;
            subject = updated;
            rejected = false;
        }
    }

    synchronized Submission pending() { return pending; }

    synchronized boolean editable() { return pending == null || rejected; }

    synchronized Submission begin(String requestId) {
        if (pending == null) pending = new Submission(requestId, text, subject.trim());
        rejected = false;
        return pending;
    }

    synchronized void reject(Submission failed) {
        if (failed == pending) rejected = true;
    }

    synchronized void acknowledge(Submission confirmed) {
        if (confirmed == pending) {
            text = "";
            subject = "";
            pending = null;
            rejected = false;
        }
    }
}
