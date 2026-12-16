-- remuda-workspace:1
-- controller:2
local function move(next_state, command)
    return {state = next_state, command = command}
end

local e = event.kind
local function reply()
    if event.binding == "same" and event.has_text and event.reply_capable
        and event.delivery == "settled" and not event.group
        and not event.attachments and not event.attachment_pending then
        return move("resuming", "resume_draft")
    end
    return move("reading", "wait")
end

if state == "idle" and e == "notification.open" then
    return move("opening", "open_thread")
elseif state == "opening" and e == "thread.ready" then
    return move("loading", "load_message")
elseif state == "loading" and e == "message.loaded" then
    return reply()
elseif state == "resuming" and e == "draft.applied" then
    return move("reading", "wait")
elseif state == "resuming" and (e == "draft.stale" or e == "draft.denied") then
    return move("reading", "wait")
elseif state == "reading" and e == "message.back" then
    return move("done", "restore_origin")
end
