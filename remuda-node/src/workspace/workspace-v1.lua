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
-- Session and Drive selection retain the native preference.
return "default"
