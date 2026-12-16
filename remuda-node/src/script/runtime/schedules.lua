local remuda, register, scope, optional_name, registry_keys, expect, deliver_pending_events = ...
local with_owner = scope.call

-- Keyed by HANDLE, not name — two schedules may share a label, or carry
-- none. A Lua table is a legal table key, and the handle already is one, so
-- there is no separate id to keep in sync with it.
remuda.schedules = {}
register("schedules", "The `remuda.schedule` registry table, keyed by the handle `schedule()` returned.", "table")

-- Keyed by NAME, unlike `remuda.schedules` above — an unnamed schedule has no
-- key to count under, so `_run_due_schedules` skips it rather than index a
-- table with nil.
remuda._schedule_fire_counts = {}
register(
  "_schedule_fire_counts",
  "Internal named-schedule fire counts. Read via `schedule_fires()`.",
  "table"
)

local Schedule = {}
Schedule.__index = Schedule
local schedule_clock_now = 0

local function invalid_delay(after)
  return after ~= nil and (type(after) ~= "number" or after < 0 or after ~= after or after == math.huge)
end

local function schedule_problem(spec)
  if not optional_name(spec.name) then
    return "a schedule's name, when given, must be a non-empty string"
  end
  if type(spec.every) ~= "number" or spec.every <= 0 then
    return "a schedule needs a positive `every` (seconds)"
  end
  if invalid_delay(spec.after) then
    return "a schedule's `after`, when given, must be a finite non-negative number of seconds"
  end
  if type(spec.run) ~= "function" then
    return "a schedule needs a `run` function"
  end
end

-- Schedules are multi-registrant, using the same split as `remuda.tool`:
-- native code provides the fixed tick while this table owns the interval and
-- callback behavior. Schedules do not survive a daemon restart.
--
-- NAME is an optional label, never an identity — two mods (or one,
-- twice) may register under the same name without one silently replacing
-- the other, the gap measured on 09-13. Ownership is the returned handle;
-- only `remuda.cancel(handle)` removes it.
function remuda.schedule(spec)
  local problem = schedule_problem(spec)
  if problem then error(problem, 2) end
  local owner = scope.current()
  local handle = setmetatable({ name = spec.name }, Schedule)
  -- With no `after`, last_run=0 preserves the daemon-uptime-dependent first
  -- firing. An explicit delay instead anchors the first deadline at creation.
  local last_run = 0
  if spec.after ~= nil then last_run = schedule_clock_now + spec.after - spec.every end
  remuda.schedules[handle] = {
    name = spec.name,
    every = spec.every,
    run = owner and function(...) return with_owner(owner, spec.run, ...) end or spec.run,
    last_run = last_run,
    owner = owner,
  }
  return handle
end
register("schedule", "Register a periodic callback, run every `every` seconds; optional `after` sets the first firing delay from creation. Without it, the first firing depends on daemon uptime.", "schedule(spec) -> handle")

-- A no-op on an already-cancelled or unrecognized handle — a caller racing
-- its own cancel, or cancelling twice, gets silence rather than an error for
-- something that already happened.
function remuda.cancel(handle)
  remuda.schedules[handle] = nil
end
register("cancel", "Cancel a schedule by the handle `schedule()` returned.", "cancel(handle) -> nil")

local function due_schedules(schedule_now)
  -- Snapshot the handles, as `emit` does: a run() that schedules must not add
  -- keys mid-`pairs` (undefined in Lua). A cancel mid-tick still takes effect.
  local handles = registry_keys(remuda.schedules)
  local due = {}
  for _, handle in ipairs(handles) do
    local schedule = remuda.schedules[handle]
    if schedule and schedule_now - schedule.last_run >= schedule.every then
      schedule.last_run = schedule_now
      if schedule.name then
        remuda._schedule_fire_counts[schedule.name] = (remuda._schedule_fire_counts[schedule.name] or 0) + 1
      end
      due[#due + 1] = { name = schedule.name or "unnamed", handle = handle }
    end
  end
  return due
end

-- Called once per native tick with the current time (seconds, native's
-- clock). Fires every schedule whose own interval has elapsed since ITS OWN
-- last run — native never sees or compares an individual interval itself.
function remuda._take_due_schedules(now)
  deliver_pending_events()
  local schedule_now = now or expect.clock() or schedule_clock_now
  schedule_clock_now = schedule_now
  expect.tick(now)
  return due_schedules(schedule_now)
end

function remuda._run_due_schedules(now)
  for _, due in ipairs(remuda._take_due_schedules(now)) do
    local schedule = remuda.schedules[due.handle]
    if schedule then
      local ok, err = pcall(schedule.run)
      if not ok then
        io.stderr:write("remuda schedule error for " .. due.name .. ": " .. tostring(err) .. "\n")
      end
    end
  end
end

function remuda._run_schedule(handle)
  local schedule = remuda.schedules[handle]
  if not schedule then return false end
  schedule.run()
  return true
end
register(
  "_run_due_schedules",
  "Fire every schedule whose interval has elapsed. Called once per native tick.",
  "_run_due_schedules(now) -> nil"
)
register(
  "_take_due_schedules",
  "Mark and return the schedules due at `now`, for the native tick to run each under its own budget.",
  "_take_due_schedules(now) -> table"
)
register("_run_schedule", "Run one schedule by handle (native tick only).", "_run_schedule(handle) -> boolean")

-- A shallow copy, the same discipline `emit`'s own hook snapshot already
-- keeps — a caller mutating what it was handed must never reach back into
-- this table.
function remuda.schedule_fires()
  local copy = {}
  for k, v in pairs(remuda._schedule_fire_counts) do
    copy[k] = v
  end
  return copy
end
register("schedule_fires", "How many times each named schedule has fired.", "schedule_fires() -> {[name]=n}")

local function remove_schedules(name, declared_schedules)
  for handle, schedule in pairs(remuda.schedules) do
    if schedule.owner == name and not declared_schedules[handle] then remuda.cancel(handle) end
  end
end

local function snapshot_schedules(name, previous)
  local saved_schedules, saved_owner_schedules = {}, {}
  for _, handle in ipairs(previous and previous.schedules or {}) do
    saved_schedules[handle] = remuda.schedules[handle]
  end
  for handle, schedule in pairs(remuda.schedules) do
    if schedule.owner == name then saved_owner_schedules[handle] = true end
  end
  return {declared = saved_schedules, owned = saved_owner_schedules}
end

local function install_schedules(name, schedules, schedule_count, state)
  local schedule_handles = {}
  for index = 1, schedule_count do
    local declared = schedules[index]
    schedule_handles[index] = with_owner(name, remuda.schedule, {
      name = declared.name,
      every = declared.every,
      after = declared.after,
      run = function() return with_owner(name, declared.run, state) end,
    })
  end
  return schedule_handles
end

local function restore_schedules(name, schedule_handles, saved)
  for _, handle in ipairs(schedule_handles) do
    remuda.cancel(handle)
  end
  -- A failing start can register schedules imperatively. They have the
  -- module owner but are absent from the declaration's schedule_handles.
  -- Preserve schedules that existed before activation; the previous
  -- activation's restart path will rebuild its own imperative schedules.
  remove_schedules(name, saved.owned)
  for handle, schedule in pairs(saved.declared) do
    remuda.schedules[handle] = schedule
  end
end

return {
  problem = schedule_problem,
  remove = remove_schedules,
  save = snapshot_schedules,
  install = install_schedules,
  restore = restore_schedules,
}
