local remuda, register, deps, registration_set = ...
local scope, nonempty, optional_type = deps.scope, deps.nonempty, deps.optional_type
local sorted_keys, insert_by_depth = deps.sorted_keys, deps.insert_by_depth
local with_owner = scope.call

-- hooks: Emacs's augroup model. `on` files a callback under an event name;
-- `group` is optional on registration but required to clear by, the same
-- asymmetry augroup has — naming a group costs nothing, but clearing without
-- one would wipe every extension's hooks at once, not just the caller's own.
remuda.hooks = {}
register("hooks", "Deprecated for reading: use `hook_list`. The `remuda.on` table, keyed by event name; it becomes read-only once no mod edits it by hand.", "table")

-- Keyed by event name, counting every `emit` call for it regardless of
-- whether a hook is registered — `remuda.hooks` above only knows the events
-- someone `on`'d, not the ones only ever `emit`'d.
remuda._event_counts = {}
register("_event_counts", "Internal event-emit counts, keyed by event name. Read via `event_counts()`.", "table")

-- Emacs add-hook DEPTH: lower runs first, ties keep registration order. The
-- same (group, id) on an event replaces its hook, so `on` is idempotent.
local function source_of(fn)
  return remuda._function_source and remuda._function_source(fn) or nil
end

local function add_hook(event, entry)
  local hooks = remuda.hooks[event] or {}
  remuda.hooks[event] = hooks
  if entry.id ~= nil then
    for i = #hooks, 1, -1 do
      if hooks[i].id == entry.id and hooks[i].group == entry.group then table.remove(hooks, i) end
    end
  end
  insert_by_depth(hooks, entry)
end

local function check_hook_group(group)
  if type(group) == "string" and group:match("^remuda%-module:") then
    error("hook groups beginning with `remuda-module:` are reserved", 3)
  end
end

function remuda.on(event, fn, opts)
  if not nonempty(event) then
    error("a hook needs an event name", 2)
  end
  if type(fn) ~= "function" then
    error("a hook needs a function", 2)
  end
  opts = opts or {}
  check_hook_group(opts.group)
  if not optional_type(opts.depth, "number") then
    error("a hook depth must be a number", 2)
  end
  add_hook(event, { fn = fn, group = opts.group, id = opts.id, depth = opts.depth or 0,
    src = source_of(fn), errors = 0, owner = scope.current() })
end
register("on", "Register a callback to run when an event fires. `opts`: `group`, `id` (same group+id replaces), `depth` (-100..100, lower first).", "on(event, fn, opts?) -> nil")

-- A snapshot, not a live reference to `remuda.hooks[event]` — a hook that
-- calls `clear_hooks` on its own group must not skip or re-run a sibling
-- still mid-iteration.
local function snapshot(event)
  remuda._event_counts[event] = (remuda._event_counts[event] or 0) + 1
  local copy = {}
  for i, hook in ipairs(remuda.hooks[event] or {}) do copy[i] = hook end
  return copy
end

-- An error is counted on its hook and logged; the caller sees "no answer".
local function call_hook(event, hook, ...)
  local result = table.pack(pcall(hook.fn, ...))
  if result[1] then return true, table.unpack(result, 2, result.n) end
  hook.errors, hook.last_error = (hook.errors or 0) + 1, tostring(result[2])
  local who = (hook.group or hook.id) and (" [" .. tostring(hook.group) .. "/" .. tostring(hook.id) .. "]") or ""
  io.stderr:write("remuda hook error for " .. event .. who .. ": " .. hook.last_error .. "\n")
  if remuda._lifecycle_start_active then
    error(hook.last_error, 0)
  end
  return false
end

function remuda.emit(event, ...)
  for _, hook in ipairs(snapshot(event)) do call_hook(event, hook, ...) end
end
register("emit", "Fire an event, running every hook registered for it.", "emit(event, ...) -> nil")

function remuda.emit_until_success(event, ...)
  for _, hook in ipairs(snapshot(event)) do
    local ok, value = call_hook(event, hook, ...)
    if ok and value ~= nil then return value end
  end
  return nil
end
register("emit_until_success", "Fire an event until a hook returns non-nil, and return that value. An erroring hook is no answer.", "emit_until_success(event, ...) -> value?")

function remuda.emit_until_failure(event, ...)
  for _, hook in ipairs(snapshot(event)) do
    local ok, value = call_hook(event, hook, ...)
    if ok and value == false then return false end
  end
  return true
end
register("emit_until_failure", "Fire an event until a hook returns false (a veto). An erroring hook is no answer, never a veto.", "emit_until_failure(event, ...) -> boolean")

function remuda.emit_filter(event, value, ...)
  for _, hook in ipairs(snapshot(event)) do
    local ok, result = call_hook(event, hook, value, ...)
    if ok and result ~= nil then value = result end
  end
  return value
end
register("emit_filter", "Thread a value through each hook as `hook(value, ...)`; nil or an error leaves it unchanged.", "emit_filter(event, value, ...) -> value")

function remuda.hook_list(event)
  local events = sorted_keys(remuda.hooks, event)
  local rows = {}
  for _, name in ipairs(events) do
    for _, hook in ipairs(remuda.hooks[name]) do
      rows[#rows + 1] = { event = name, group = hook.group, id = hook.id, depth = hook.depth or 0,
        owner = hook.owner, src = hook.src, errors = hook.errors or 0, last_error = hook.last_error }
    end
  end
  return rows
end
register("hook_list", "Copies of the registered hooks, for one event or all, in run order.", "hook_list(event?) -> {{event, group, id, depth, owner, src, errors, last_error}...}")

-- A shallow copy, the same discipline `emit` itself already keeps for its own
-- hook snapshot above — a caller mutating what it was handed must never
-- reach back into this table.
function remuda.event_counts()
  local copy = {}
  for k, v in pairs(remuda._event_counts) do
    copy[k] = v
  end
  return copy
end
register("event_counts", "How many times each event has been emitted.", "event_counts() -> {[event]=n}")

-- Every hook in GROUP, across every event — an augroup clears as a unit
-- regardless of which events its members are on, so one extension's cleanup
-- can never reach a hook another extension (or group) registered.
local function remove_hooks(owned)
  for event, registered in pairs(remuda.hooks) do
    local kept = {}
    for _, hook in ipairs(registered) do
      if not owned(hook) then
        kept[#kept + 1] = hook
      end
    end
    remuda.hooks[event] = kept
  end
end

function remuda.clear_hooks(opts)
  opts = opts or {}
  if opts.group == nil then
    error("clear_hooks needs a `group` — clearing every hook at once is not offered", 2)
  end
  check_hook_group(opts.group)
  remove_hooks(function(hook) return hook.group == opts.group end)
end
register("clear_hooks", "Remove every hook registered under a group.", "clear_hooks(opts) -> nil")

local function install_hooks(name, group, hooks, hook_count, state)
  for index = 1, hook_count do
    local hook = hooks[index]
    add_hook(hook.event, { fn = function(...)
      return with_owner(name, hook.run, state, ...)
    end, group = group, id = hook.id, depth = type(hook.depth) == "number" and hook.depth or 0,
      src = source_of(hook.run), errors = 0 })
  end
end

local function save_hooks()
  local saved_hooks = {}
  for event, registered in pairs(remuda.hooks) do
    saved_hooks[event] = { table.unpack(registered) }
  end
  return saved_hooks
end

local function restore_hooks(saved_hooks, owned)
  for event, registered in pairs(remuda.hooks) do
    local restored = saved_hooks[event] or {}
    local known = registration_set(restored)
    for _, hook in ipairs(registered) do
      if not owned(hook) and not known[hook] then
        restored[#restored + 1] = hook
      end
    end
    -- Survivors were appended; put them back by depth. table.sort is not
    -- stable, so ties fall back to their position.
    local position = {}
    for index, hook in ipairs(restored) do position[hook] = index end
    table.sort(restored, function(a, b)
      local left, right = a.depth or 0, b.depth or 0
      if left ~= right then return left < right end
      return position[a] < position[b]
    end)
    remuda.hooks[event] = restored
  end
end

return {
  save = save_hooks,
  remove = remove_hooks,
  install = install_hooks,
  restore = restore_hooks,
}
