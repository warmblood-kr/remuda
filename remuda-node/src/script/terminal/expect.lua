local remuda, register, nonempty = ...

local pending_expects = {}
local expect_clock_now
local function matches_screen(matcher, screen)
  if type(matcher) == "function" then return not not matcher(screen) end
  if type(matcher) == "string" then return screen:find(matcher) ~= nil end
  return false
end
local function run_expect_action(branch, screen, handle)
  local action = branch.action
  if type(action) == "function" then return action(screen, handle) end
  if type(action) == "string" then action = { action } end
  if type(action) == "table" then
    for _, key in ipairs(action) do remuda.key(handle.session, key) end
    return
  end
  if action ~= nil then error("expect branch action must be a function or key list", 0) end
end

local function expect_error(handle, err, screen)
  local state, options = handle.state, handle.options
  state.status, state.error = "error", err
  if options.on_error then pcall(options.on_error, err, handle) end
  return state.status, nil, screen
end

local function expect_time(handle, now)
  if now == nil and handle.options.now then
    local ok, value = pcall(handle.options.now)
    if not ok then return nil, value end
    now = value
  end
  return now or expect_clock_now or 0
end

local function next_poll(options, now)
  return now + (tonumber(options.interval) or 1)
end

local function expect_due(handle, now, force)
  local state, options = handle.state, handle.options
  if not state.deadline then
    state.deadline = now + handle.timeout
    state.next_at = next_poll(options, now)
    return force
  end
  if not force and now < state.next_at then return false end
  return true
end

local function expect_action(handle, branch, index, screen, now)
  local state, options = handle.state, handle.options
  local ran, err = pcall(run_expect_action, branch, screen, handle)
  if not ran then return expect_error(handle, err, screen) end
  state.screen, state.branch, state.last_screen = screen, branch.id or index, screen
  if branch.continue then
    state.disarmed = state.disarmed or {}
    state.disarmed[index] = true
    state.next_at = next_poll(options, now)
    state.last_result = "continue"
    return "continue", state.branch, screen
  end
  state.status = "matched"
  return state.status, state.branch, screen
end

local function finish_expect(handle, status, screen, callback)
  local state = handle.state
  state.status, state.screen = status, screen
  if callback then
    local ok, err = pcall(callback, screen, handle)
    if not ok then state.error = err end
  end
  return state.status, nil, screen
end

local function expect_unmatched(handle, screen, now, matched_disarmed)
  local state, options = handle.state, handle.options
  if not matched_disarmed then
    local ok, unknown = pcall(matches_screen, options.unknown, screen)
    if not ok then return expect_error(handle, unknown, screen) end
    state.last_screen = screen
    if unknown then return finish_expect(handle, "unknown", screen, options.on_unknown) end
  end
  if now >= state.deadline then
    return finish_expect(handle, "timeout", screen, options.on_timeout)
  end
  state.next_at = next_poll(options, now)
  return "waiting", nil, screen
end

local function match_branch(branch, screen, state, index)
  if not matches_screen(branch.match, screen) then
    if state.disarmed then state.disarmed[index] = nil end
    return "miss"
  end
  if branch.continue and state.disarmed and state.disarmed[index] then return "held" end
  return "fire"
end

local function expect_branches(handle, screen, now)
  local matched_disarmed = false
  for index, branch in ipairs(handle.branches) do
    local ok, result = pcall(match_branch, branch, screen, handle.state, index)
    if not ok then return expect_error(handle, result, screen) end
    if result == "fire" then return expect_action(handle, branch, index, screen, now) end
    if result == "held" then matched_disarmed = true end
  end
  return expect_unmatched(handle, screen, now, matched_disarmed)
end

-- Timer ticks respect the polling interval. Session output forces a fresh capture.
local function expect_step(handle, now, force)
  local state, options = handle.state, handle.options
  if state.status ~= "pending" then return state.status, state.branch, state.screen end
  state.last_result = nil
  local time, err = expect_time(handle, now)
  if not time then return expect_error(handle, err) end
  if not expect_due(handle, time, force) then return "waiting" end
  local captured, screen = pcall(options.capture or remuda.capture, handle.session)
  if not captured then return expect_error(handle, screen) end
  if type(screen) ~= "string" then return expect_error(handle, "capture did not return a screen string") end
  return expect_branches(handle, screen, time)
end

local function expect_timing(options)
  if type(options) ~= "table" then error("expect options must be a table", 3) end
  local timeout = tonumber(options.timeout) or 30
  local interval = tonumber(options.interval) or 1
  if timeout <= 0 or interval <= 0 then error("expect timeout and interval must be positive", 3) end
  return timeout
end

function remuda.expect(session, branches, options)
  if not nonempty(session) then error("expect needs a session name", 2) end
  if type(branches) ~= "table" or #branches == 0 then error("expect needs at least one branch", 2) end
  options = options or {}
  local timeout = expect_timing(options)
  local handle = {
    session = session,
    branches = branches,
    options = options,
    timeout = timeout,
    state = { status = "pending" },
  }
  function handle:cancel()
    if self.state.status == "pending" then self.state.status = "cancelled" end
  end
  pending_expects[#pending_expects + 1] = handle
  return handle
end
register("expect", "Watch a session asynchronously. Branches match a Lua pattern or predicate and run a key list or callback; `continue` keeps watching. Options accept a bounded timeout and unknown-screen matcher/callback.", "expect(session, branches, options?) -> handle")

-- A clock tick wakes every expectation. Output wakes only its own session.
local function wake_expects(now, session, force)
  local keep = {}
  for _, handle in ipairs(pending_expects) do
    if not force or handle.session == session then
      local ok, err = pcall(expect_step, handle, now, force)
      if not ok then expect_error(handle, err) end
    end
    if handle.state.status == "pending" then keep[#keep + 1] = handle end
  end
  pending_expects = keep
end

local function expect_tick(now)
  expect_clock_now = now or expect_clock_now or 0
  wake_expects(now)
end

local function option_label(line)
  local markers = { "│", "┃", "❯", "›", ">" }
  line = line:gsub("^%s+", "")
  for _ = 1, #markers do
    local stripped = false
    for _, marker in ipairs(markers) do
      if line:sub(1, #marker) == marker then
        line = line:sub(#marker + 1):gsub("^%s+", "")
        stripped = true
        break
      end
    end
    if not stripped then break end
  end
  return line:match("^%s*(%d+)[%.)]%s*(.-)%s*$")
end

function remuda.expect_option(screen, matches)
  if type(screen) ~= "string" or type(matches) ~= "function" then return nil end
  local found
  for line in (screen .. "\n"):gmatch("(.-)\n") do
    local number, label = option_label(line)
    if number and matches(label) then
      if found then return nil end
      found = number
    end
  end
  return found
end
register("expect_option", "Pick a unique numbered menu option by its label.", "expect_option(screen, label_predicate) -> number|nil")

local function tick_expectations(now)
  -- Preserve expectation-specific injected clocks: nil here lets each
  -- expectation's options.now() supply its own time, while schedule_now is
  -- the fallback clock only for periodic schedules.
  local expect_ok, expect_err = pcall(expect_tick, now)
  if not expect_ok and io and io.stderr then
    io.stderr:write("remuda.expect tick failed: " .. tostring(expect_err) .. "\n")
  end
end

return {
  tick = tick_expectations,
  clock = function() return expect_clock_now end,
  on_output = function(name) wake_expects(expect_clock_now, name, true) end,
  matches_screen = matches_screen,
}
