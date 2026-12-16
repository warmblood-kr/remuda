-- remuda-workspace:1
-- controller:1
local function move(next_state, command)
    return function() return {state = next_state, command = command} end
end

local function choose(condition, yes, no)
    if condition then return yes end
    return no
end

local e = event.kind
local function transition()
    local restore = move("done", "review.restore_origin")
    local transitions = {
        idle = {
            ["notification.open"] = move("opening", "open_thread"),
            ["review.begin"] = choose(wide, move("fetching", "review.read"), move("done", "native")),
        },
        pending = {["notification.confirmed"] = move("opening", "open_thread")},
        opening = {["thread.ready"] = move("loading", "load_message")},
        loading = {["message.loaded"] = move("reading", "wait")},
        reading = {
            ["review.returned"] = move("reading", choose(resume, "focus_draft", "wait")),
            ["message.back"] = move("done", "restore_origin"),
        },
        confirming = {
            ["review.confirmed"] = move("fetching", "review.read"),
            ["review.cancelled"] = restore,
        },
        fetching = {
            ["review.ready"] = move("viewing", "review.focus_document"),
            ["review.failed"] = restore,
            ["review.closed"] = restore,
            ["review.cancelled"] = restore,
        },
        viewing = {["review.closed"] = restore},
    }
    local phase = transitions[state]
    local handle = phase and phase[e]
    return handle and handle()
end

if state then return transition() end

-- Each action has one entry. Unknown actions retain the native preference.
local actions = {
    ["workspace.open"] = {available_first=false, unread_first=false,
        participants_only=false, compact_sidebar=false, confirm_web=false},
    ["threads.open"] = choose(event.unread_only, "threads.unread", "threads.all"),
    ["schedule.saved"] = choose(event.all, "schedule.all", "schedule.session"),
    ["document.closed"] = choose(event.has_next, "document.next", "document.previous"),
    ["drive.uploaded"] = "drive.expand",
    ["cluster.failed"] = "cluster.list",
    ["attachment.failed"] = "attachment.error",
    ["reply.selected"] = "reply.focus",
    ["node.open"] = "node.dismiss_sidebar",
    ["alert.open"] = "alert.terminal",
    ["line.failed"] = "line.native",
    ["session.ended"] = "session.keep_snapshot",
}
return actions[e] or "default"
