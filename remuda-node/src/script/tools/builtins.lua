local remuda, matches_screen, new_pending_handle = ...

-- The first word, and the one `docs/steps/008` found missing: readiness. Driving an
-- agent means waiting for it, and every caller so far has written this loop
-- again — `tests/api/v1.lua` has its own copy.
remuda.tool({
  name = "wait_for",
  about = "Wait until a session's screen matches a Lua pattern, then answer with "
    .. "that screen. Fails when the deadline passes instead of answering with a "
    .. "screen that does not match. Use it after `send` rather than guessing a delay.",
  args = {
    session = "The session to watch.",
    pattern = "A Lua pattern the screen must match. `%$ %s*$` is a shell prompt.",
    seconds = "How long to wait before giving up. Default 30; positive and at most 300.",
  },
  needs = { "session", "pattern" },
  run = function(a)
    -- MCP argument values arrive as strings; every schema this frame emits says
    -- so. A number is what this one means, and `tonumber` is where that is said.
    local seconds = tonumber(a.seconds) or 30
    if seconds ~= seconds or seconds <= 0 or seconds > 300 then
      error("wait_for seconds must be positive and no greater than 300", 0)
    end
    local deadline = remuda.clock() + seconds * 1000
    local screen = remuda.capture(a.session)
    if matches_screen(a.pattern, screen) then
      return screen
    end

    local timer
    local pending = new_pending_handle(seconds + 1, function()
      if timer then timer:cancel() end
    end)
    local function reject_deadline()
      pending:reject(string.format(
        "%s never matched %q within %gs. last screen:\n%s",
        a.session,
        a.pattern,
        seconds,
        screen or ""
      ))
    end
    local poll
    poll = function()
      timer = nil
      local ok, latest = pcall(remuda.capture, a.session)
      if not ok then
        pending:reject(tostring(latest))
        return
      end
      screen = latest
      if matches_screen(a.pattern, screen) then
        pending:resolve(0, screen, "")
        return
      end
      local remaining = (deadline - remuda.clock()) / 1000
      if remaining <= 0 then
        reject_deadline()
        return
      end
      timer = remuda.after(math.max(0.01, math.min(0.1, remaining)), poll)
    end
    timer = remuda.after(math.max(0.01, math.min(0.1, seconds)), poll)
    return pending
  end,
})

-- request_counts/schedule_skips (docs/steps/033's follow-up) were readable from
-- Lua but not MCP: remuda._call only reaches remuda.tools, a separate
-- registry from the top-level remuda table these two already live on.
-- Registering them here is the fix — the same remuda.tool every other MCP
-- tool already uses, not a new mechanism.
remuda.tool({
  name = "request_counts",
  about = "The daemon's own request-dispatch counts (list/eval/capture_styled), "
    .. "counted at the one place every round trip crosses. Use it to measure "
    .. "how many round trips a real operation actually costs.",
  run = function()
    local c = remuda.request_counts()
    return "list=" .. c.list .. ",eval=" .. c.eval .. ",capture_styled=" .. c.capture_styled
  end,
})

remuda.tool({
  name = "schedule_skips",
  about = "How many periodic-schedule ticks the daemon has skipped because "
    .. "the previous tick's callback was still running, and how many of "
    .. "those skips are still consecutive right now.",
  run = function()
    local c = remuda.schedule_skips()
    return "consecutive=" .. c.consecutive .. ",total=" .. c.total
  end,
})
