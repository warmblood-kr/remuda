-- remuda-workspace:1
-- controller:2
local function move(next_state, command)
    return function() return {state = next_state, command = command} end
end

local e = event.kind
local wait = move("reading", "wait")
local resume = move("resuming", "resume_draft")
local function reply()
    if event.binding == "same" and event.has_text and event.reply_capable
        and event.delivery == "settled" and not event.group
        and not event.attachments and not event.attachment_pending then
        return resume()
    end
    return wait()
end

local restore = move("done", "review.restore_origin")
local exits = {
    ["review.closed"] = restore,
    ["review.failed"] = restore,
    ["review.cancelled"] = restore,
}
local transitions = {
    idle = {
        ["notification.open"] = move("opening", "open_thread"),
        ["review.begin"] = move("fetching", "review.read"),
    },
    opening = {["thread.ready"] = move("loading", "load_message")},
    loading = {["message.loaded"] = reply},
    reading = {
        ["review.returned"] = event.closed and reply or wait,
        ["message.back"] = move("done", "restore_origin"),
    },
    fetching = {["review.ready"] = move("viewing", "review.focus_document")},
    resuming = {
        ["draft.applied"] = wait,
        ["draft.stale"] = wait,
        ["draft.denied"] = wait,
    },
}
local phase = transitions[state]
local handle = exits[e] or (phase and phase[e])
return handle and handle()
