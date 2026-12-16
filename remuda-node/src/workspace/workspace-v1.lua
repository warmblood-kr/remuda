-- remuda-workspace:1
-- controller:1
local function move(next_state, command)
    return {state = next_state, command = command}
end

local e = event.kind
if state then
    if state == "idle" and e == "notification.open" then
        return move("opening", "open_thread")
    elseif state == "pending" and e == "notification.confirmed" then
        return move("opening", "open_thread")
    elseif state == "opening" and e == "thread.ready" then
        return move("loading", "load_message")
    elseif state == "loading" and e == "message.loaded" then
        return move("reading", "wait")
    elseif state == "reading" and e == "review.returned" then
        return move("reading", resume and "focus_draft" or "wait")
    elseif state == "reading" and e == "message.back" then
        return move("done", "restore_origin")
    elseif state == "idle" and e == "review.begin" then
        if wide then return move("fetching", "review.read") end
        return move("done", "native")
    elseif state == "confirming" and e == "review.confirmed" then
        return move("fetching", "review.read")
    elseif state == "fetching" and e == "review.ready" then
        return move("viewing", "review.focus_document")
    elseif (state == "viewing" and e == "review.closed")
        or (state == "fetching" and (e == "review.failed" or e == "review.closed" or e == "review.cancelled"))
        or (state == "confirming" and e == "review.cancelled") then
        return move("done", "review.restore_origin")
    end
    return
end
-- Snapshot preferences once per view, outside paint and key handling.
if e == "workspace.open" then
    return {available_first=false, unread_first=false, participants_only=false,
            compact_sidebar=false, confirm_web=false}
end
-- Existing defaults expressed as presentation decisions.
if e == "threads.open" then return event.unread_only and "threads.unread" or "threads.all" end
if e == "schedule.saved" then return event.all and "schedule.all" or "schedule.session" end
if e == "document.closed" then return event.has_next and "document.next" or "document.previous" end
if e == "drive.uploaded" then return "drive.expand" end
if e == "cluster.failed" then return "cluster.list" end
if e == "attachment.failed" then return "attachment.error" end
if e == "reply.selected" then return "reply.focus" end
if e == "node.open" then return "node.dismiss_sidebar" end
if e == "alert.open" then return "alert.terminal" end
if e == "line.failed" then return "line.native" end
if e == "session.ended" then return "session.keep_snapshot" end
-- Session and Drive selection retain the native preference.
return "default"
