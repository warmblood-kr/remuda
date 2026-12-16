-- Private chunks supplied by the host. Only this file chooses installation order.
local bundle = ...

local function nonempty(value)
  return type(value) == "string" and value ~= ""
end

local function optional_type(value, kind)
  return value == nil or type(value) == kind
end

local function optional_name(value)
  return value == nil or nonempty(value)
end

local function positive_integer(value, limit)
  return type(value) == "number" and value % 1 == 0 and value >= 1 and value <= limit
end

-- One row per word, Rust's own bindings included (`script.rs`'s `WORDS`
-- populates this table before this file loads) — `remuda doc` reads it.
local function register(name, about, signature)
  remuda._registry[name] = { name = name, about = about, signature = signature }
end

local function registry_keys(registry, only)
  if only ~= nil then
    if registry[only] ~= nil then return {only} end
    return {}
  end
  local keys = {}
  for key in pairs(registry) do keys[#keys + 1] = key end
  return keys
end

local function sorted_keys(registry, only)
  local keys = registry_keys(registry, only)
  -- Lua's hash order differs between runs, and `tools/list` is something a
  -- person diffs. Sorted, so the same registry always renders the same list.
  table.sort(keys)
  return keys
end

local arg_list, quoted = bundle.registry_formats(remuda, register, sorted_keys)

local function owned_values(name, owners, values)
  local saved = {}
  for key, owner in pairs(owners) do
    if owner == name then saved[key] = values[key] end
  end
  return saved
end

local scope = bundle.owner(remuda, register, owned_values)
local with_owner = scope.call
local cancel_owner_timers = bundle.timers(remuda, register, scope)
local keymaps = nil
if remuda._keymap_factory then
  local api
  api, keymaps = remuda._keymap_factory(scope.current,
    remuda._keymap_validate, remuda._keymap_config_status, remuda._keymap_validate_help, register)
  for name, fn in pairs(api) do remuda[name] = fn end
  remuda._keymap_factory, remuda._keymap_validate, remuda._keymap_config_status, remuda._keymap_validate_help = nil, nil, nil, nil
end

-- The handler's `caller.env` holds forwarded CLI environment values and must
-- not be used for authorization. Capture the native word before user Lua can
-- replace remuda.caller; its result is merged into the handler's caller data.
local native_caller = remuda.caller
local native_caller_live = remuda._caller_live
local function caller_context()
  local context = native_caller()
  if context.kind == "session" then
    native_caller_live(context.session, context.instance_id)
  end
  return context
end

local extensions = bundle.extension_commands(remuda, register, scope.current, nonempty, caller_context, owned_values)
local new_pending_handle, deliver_pending_events = bundle.pending(remuda, register, optional_type)
_G.__remuda_pending_tick = deliver_pending_events

local tool_registry = bundle.registry(remuda, register, scope, nonempty, positive_integer, arg_list)

local expect = bundle.expect(remuda, register, nonempty)

local scheduler = bundle.schedules(remuda, register, scope, optional_name, registry_keys, expect, deliver_pending_events)

-- Equal depths retain registration order, including after replacement.
local function insert_by_depth(entries, entry)
  local at = #entries + 1
  while at > 1 and (entries[at - 1].depth or 0) > entry.depth do at = at - 1 end
  table.insert(entries, at, entry)
end

local function registration_set(items)
  local set = {}
  for _, item in ipairs(items or {}) do set[item] = true end
  return set
end

local hook_registry = bundle.hooks(remuda, register, scope, nonempty, optional_type, sorted_keys, insert_by_depth, registration_set)
remuda.on("session_output", expect.on_output,
  { group = "remuda.expect", id = "session-output" })

local advice_registry = bundle.advice(remuda, register, scope, nonempty, optional_type, sorted_keys, insert_by_depth)

local function array_length(value, label)
  if type(value) ~= "table" then
    error(label .. " must be an array", 0)
  end
  local length = #value
  for key in pairs(value) do
    if not positive_integer(key, length) then
      error(label .. " must be a dense array", 0)
    end
  end
  return length
end

local points = bundle.contributions(remuda, register, scope.current, nonempty, optional_type, array_length)
local mod_state = bundle.state(with_owner, positive_integer)

-- Opt-in lifecycle-managed mods keep their initialized state in the image and
-- declare registrations as data. Reload stages the declaration and migrations
-- before replacing the mod's hook group and tools.
local modules = {}
remuda._module_resume_supported = true
register("_module_resume_supported", "Whether rollback supports a cached resume callback without clearing restored registrations.", "_module_resume_supported: boolean")
-- Rollback restores the old activation's declared registrations from the
-- snapshot. Its start() must rebuild only the imperative registrations it
-- created, so discard those owner-tagged effects before running it again.
local function clear_imperative_module_registrations(name, activation)
  cancel_owner_timers(name)
  if keymaps then keymaps.drop(name) end
  hook_registry.remove(function(hook) return hook.owner == name end)
  scheduler.remove(name, registration_set(activation.schedules))
  tool_registry.remove(name, registration_set(activation.tools))
  advice_registry.remove(name, registration_set(activation.advice))
  points.remove(name, registration_set(activation.contributions))
  extensions.remove(name)
  scope.remove(name)
end

local function stop_module_activation(name, module)
  if not module or not module.stop or module.stopped
    or (module.start and not module.start_attempted) then return end
  module.stopped = true
  local ok, err = pcall(module.stop, module.state)
  if not ok then
    io.stderr:write("remuda module stop error for " .. name .. ": " .. tostring(err) .. "\n")
  end
end

-- Source refresh must ask the active version before replacing any registrations.
function remuda._source_refresh_check(name)
  local active = modules[name]
  if not active then return end
  if not active.source_refresh_ready then
    error("source refresh deferred: active mod lacks source_refresh_ready; explicitly reload it when idle before using source refresh", 0)
  end
  if not active.resume then
    error("source refresh deferred: active mod lacks resume; explicitly reload it when idle before using source refresh", 0)
  end
  local reason = active.source_refresh_ready(active.state)
  if reason ~= nil then error("source refresh deferred: " .. tostring(reason) .. "; retry when idle", 0) end
end

local function module_version(candidate)
  if type(candidate) ~= "table" or candidate.api ~= "remuda-module-v1" then
    error("mod entry must return a remuda-module-v1 declaration", 0)
  end
  local version = candidate.state_version
  if not positive_integer(version, math.huge) then
    error("module state_version must be a positive integer", 0)
  end
  if type(candidate.initialize) ~= "function" then
    error("module declaration needs an initialize function", 0)
  end
  return version
end

local function validate_callbacks(candidate, keys)
  for _, key in ipairs(keys) do
    if not optional_type(candidate[key], "function") then
      error("module " .. key .. " must be a function", 0)
    end
  end
end

local function ready_timeout(candidate)
  local timeout_ms = candidate.timeout_ms
  if timeout_ms == nil then timeout_ms = 30000 end
  if candidate.ready ~= nil and not positive_integer(timeout_ms, 240000) then
    error("module timeout_ms must be an integer from 1 through 240000", 0)
  end
  if candidate.ready == nil and candidate.timeout_ms ~= nil then
    error("module timeout_ms requires a ready function", 0)
  end
  return timeout_ms
end

local function runnable(entry)
  return type(entry) == "table" and type(entry.run) == "function"
end

local function prepare_hooks(candidate)
  local hooks = candidate.hooks or {}
  local hook_count = array_length(hooks, "module hooks")
  for index = 1, hook_count do
    local hook = hooks[index]
    if not runnable(hook) or not nonempty(hook.event) then
      error("each module hook needs a non-empty event and run function", 0)
    end
  end
  return hooks, hook_count
end

local function prepare_tools(name, candidate)
  local tools = candidate.tools or {}
  return tool_registry.prepare(name, tools, array_length(tools, "module tools"))
end

local function prepare_schedules(candidate)
  local schedules = candidate.schedules or {}
  local schedule_count = array_length(schedules, "module schedules")
  for index = 1, schedule_count do
    local schedule = schedules[index]
    if type(schedule) ~= "table" or scheduler.problem(schedule) then
      error("each module schedule needs a positive every, a run function, an optional finite non-negative after, and an optional non-empty name", 0)
    end
  end
  return schedules, schedule_count
end

local function prepare_advice(candidate)
  local declared_advice = candidate.advice or {}
  local advice_count = array_length(declared_advice, "module advice")
  for index = 1, advice_count do
    local advice = declared_advice[index]
    if not runnable(advice) or not advice_registry.supports(advice.how)
      or not nonempty(advice.id) then
      error("each module advice needs a path, a known how, an id and a run function", 0)
    end
    advice_registry.check_target(advice.path)
  end
  return declared_advice, advice_count
end

local empty_activation = {tools = {}, schedules = {}}
local function snapshot_registrations(name, tool_names, previous)
  local saved_keys = keymaps and keymaps.save(name)
  local saved_advice = advice_registry.save()
  local saved_fields = scope.save(name)
  local saved_hooks = hook_registry.save()
  local saved_tools = tool_registry.save(name, tool_names, previous)
  local schedules = scheduler.save(name, previous)
  local saved_contributions = points.save()
  local saved_commands = extensions.save(name)
  return {
    hooks = saved_hooks, commands = saved_commands, fields = saved_fields,
    keys = saved_keys, advice = saved_advice, tools = saved_tools,
    schedules = schedules, contributions = saved_contributions,
  }
end

local function replace_bindings(name, declared_advice, advice_count, state)
  extensions.remove(name)
  advice_registry.remove(name, {})
  if keymaps then keymaps.drop(name) end
  -- The mod's fields go too; `start` recreates the ones it still defines,
  -- and advice on those re-attaches (a field not recreated takes its advice).
  scope.remove(name)
  for index = 1, advice_count do
    local advice = declared_advice[index]
    with_owner(name, remuda.advise, advice.path, advice.how, function(...)
      return with_owner(name, advice.run, state, ...)
    end, { id = advice.id, depth = advice.depth })
  end
end

local function new_activation(name, candidate, state, version, timeout_ms, tool_names, schedule_handles, declared_contributions)
  local function owned_callback(key)
    if candidate[key] then
      return function(module_state) return with_owner(name, candidate[key], module_state) end
    end
  end
  local activation
  local start = candidate.start and function(started_state)
    activation.start_attempted = true
    local result = with_owner(name, candidate.start, started_state)
    activation.started = true
    activation.rollback = nil -- the current caller still holds its own rollback
    return result
  end
  activation = {
    version = version,
    state = state,
    tools = tool_names,
    schedules = schedule_handles,
    advice = {},
    contributions = declared_contributions,
    stop = owned_callback("stop"),
    start = start,
    commands = owned_callback("commands"),
    resume = owned_callback("resume"),
    started = false,
    start_attempted = false,
    source_refresh_ready = owned_callback("source_refresh_ready"),
    daemon_reload_ready = owned_callback("daemon_reload_ready"),
    ready = owned_callback("ready"),
    timeout_ms = timeout_ms,
    stopped = false,
  }
  return activation
end

local function restore_bindings(name, saved)
  extensions.restore(name, saved.commands)
  scope.restore(name, saved.fields)
  if keymaps then keymaps.restore(name, saved.keys) end
  advice_registry.restore(saved.advice)
end

local function discard_failed_restart(name, previous, owned)
  hook_registry.remove(owned)
  tool_registry.unregister(name, previous)
  for _, handle in ipairs(previous.schedules) do remuda.cancel(handle) end
  extensions.remove(name)
  scope.remove(name)
  if keymaps then keymaps.drop(name) end
  advice_registry.remove(name, {})
  points.remove(name, {})
  modules[name] = nil
end

local function restart_module(name, previous, owned)
  -- Memoized starts cannot rebuild registrations after they have been cleared.
  -- A resume callback reopens stopped resources against the restored snapshot;
  -- it must not register the same hooks/schedules again or reread changed code.
  local restart = previous and (previous.resume or (previous.stopped and previous.start))
  if restart then
    if not previous.resume then clear_imperative_module_registrations(name, previous) end
    local was_active = remuda._lifecycle_start_active
    remuda._lifecycle_start_active = true
    local ok, err = pcall(restart, previous.state)
    remuda._lifecycle_start_active = was_active
    if ok then
      previous.stopped = false
    else
      io.stderr:write("remuda module restart error for " .. name .. ": " .. tostring(err) .. "\n")
      discard_failed_restart(name, previous, owned)
    end
  end
end

local function rollback_activation(name, activation, previous, saved, owned)
  stop_module_activation(name, activation)
  cancel_owner_timers(name)
  hook_registry.restore(saved.hooks, owned)
  tool_registry.restore(saved.tools)
  scheduler.restore(name, activation.schedules, saved.schedules)
  restore_bindings(name, saved)
  points.restore(name, saved.contributions)
  modules[name] = previous
  restart_module(name, previous, owned)
end

local function start_for_launch(activation, previous, commands_only, rollback)
  -- Only a deferred start needs the snapshot after this call completes.
  if commands_only and activation.commands and not (previous or empty_activation).started then
    if activation.start then activation.rollback = rollback end
    return nil
  end
  return activation.start
end

local function activate_candidate(name, candidate, commands_only)
  local version = module_version(candidate)
  validate_callbacks(candidate, {"start", "commands", "stop", "resume", "ready"})
  local timeout_ms = ready_timeout(candidate)
  local hooks, hook_count = prepare_hooks(candidate)
  local tools, prepared_tools, tool_names = prepare_tools(name, candidate)
  local schedules, schedule_count = prepare_schedules(candidate)
  local declared_advice, advice_count = prepare_advice(candidate)
  local contributes = points.prepare(name, candidate)
  local migrations = mod_state.migrations(candidate, version)
  validate_callbacks(candidate, {"source_refresh_ready", "daemon_reload_ready"})
  local previous = modules[name]
  local state = mod_state.prepare(name, candidate, previous, migrations, version)

  -- A user may now own a key that removing this mod would expose.
  if previous and keymaps then keymaps.check_drop(name) end

  -- Stop the previous activation while it still owns its registrations and
  -- before the replacement's start can run. A cleanup error is diagnostic,
  -- not a reason to prevent reload.
  stop_module_activation(name, previous)
  cancel_owner_timers(name)

  -- Snapshot what this activation replaces, so a failing `start` can put the
  -- previous activation back (#129). State mutated by that `start` stays.
  local saved = snapshot_registrations(name, tool_names, previous)

  -- Everything the mod owns goes: its reserved group (declared hooks) and
  -- whatever it registered imperatively in its own extent.
  local group = "remuda-module:" .. name
  local function owned(hook) return hook.group == group or hook.owner == name end
  replace_bindings(name, declared_advice, advice_count, state)
  hook_registry.remove(owned)
  tool_registry.unregister(name, previous)
  hook_registry.install(name, group, hooks, hook_count, state)
  tool_registry.install(name, tools, prepared_tools, state)
  for _, handle in ipairs((previous or empty_activation).schedules) do
    remuda.cancel(handle)
  end
  points.remove(name, {})
  local declared_contributions = points.install(name, contributes, state)
  local schedule_handles = scheduler.install(name, schedules, schedule_count, state)
  local activation = new_activation(name, candidate, state, version, timeout_ms,
    tool_names, schedule_handles, declared_contributions)
  advice_registry.record(name, activation, declared_advice, advice_count)
  modules[name] = activation

  local function rollback()
    rollback_activation(name, activation, previous, saved, owned)
  end
  local start = start_for_launch(activation, previous, commands_only, rollback)
  return true, state, start, rollback, activation.commands
end

-- REACTIVATE false is `exec`: ensure the mod is active and launch a
-- commands-only activation once; leave a started mod alone. Only `reload`
-- replaces an activation and re-runs its hooks (#116).
-- A `start` that failed rolls back (#129), so the next `exec` retries it.
function remuda._activate_module(name, candidate, reactivate, commands_only)
  if not nonempty(name) then
    error("module name must be a non-empty string", 0)
  end
  if reactivate == false and modules[name] ~= nil then
    local active = modules[name]
    if not commands_only and not active.started and active.start then
      return false, active.state, active.start, active.rollback, nil
    end
    return false
  end
  return activate_candidate(name, candidate, commands_only)
end

-- Called by the daemon's clean shutdown path. A snapshot avoids mutation
-- hazards if a stop callback activates another module.
function remuda._stop_modules()
  local active = {}
  for name, module in pairs(modules) do active[#active + 1] = { name, module } end
  for _, pair in ipairs(active) do
    local name, module = pair[1], pair[2]
    stop_module_activation(name, module)
    cancel_owner_timers(name)
  end
end

-- `remuda reload` asks every active mod before it hands the daemon over.
-- daemon_reload_ready(state) returns nil when a reload is fine now, or a
-- reason; a mod without it never blocks. One line per mod that says no.
function remuda._daemon_reload_check()
  local names = {}
  for name, module in pairs(modules) do
    if module.daemon_reload_ready and not module.stopped then
      names[#names + 1] = name
    end
  end
  table.sort(names)
  local busy = {}
  for _, name in ipairs(names) do
    local module = modules[name]
    local ok, reason = pcall(module.daemon_reload_ready, module.state)
    if not ok then
      busy[#busy + 1] = "mod " .. name .. ": daemon_reload_ready failed: " .. tostring(reason)
    elseif reason ~= nil then
      busy[#busy + 1] = "mod " .. name .. ": " .. tostring(reason)
    end
  end
  return table.concat(busy, "\n")
end
register("_daemon_reload_check", "Internal: why active mods say a daemon reload must wait, one line each.", "_daemon_reload_check() -> string")

-- The CLI polls this small lifecycle result between Eval requests. Keep the
-- readiness callback in the declaration table, not as another public remuda
-- word; an absent callback preserves today's immediate exec completion.
local function readiness_result(ready, message, timeout_ms)
  if message == nil then
    if ready == true then return { status = "ready" } end
    if ready == nil then return { status = "pending", timeout_ms = timeout_ms } end
  elseif ready == nil and type(message) == "string" then
    return { status = "failed", message = message }
  end
  return {
    status = "failed",
    message = "ready must return true, nil, or nil, message",
  }
end
function remuda._module_readiness(name)
  local module = modules[name]
  if not module or not module.ready then return { status = "ready" } end
  local ok, ready, message = pcall(module.ready, module.state)
  if not ok then return { status = "failed", message = tostring(ready) } end
  return readiness_result(ready, message, module.timeout_ms)
end

register("_module_readiness", "Internal readiness poll for remuda exec.", "_module_readiness(name) -> {status, timeout_ms?, message?}")

bundle.handles(remuda, register, nonempty, sorted_keys)
bundle.mcp(remuda, register, sorted_keys, quoted, caller_context)
bundle.input(remuda, register, nonempty, optional_type, positive_integer)
bundle.session_list(remuda, register, nonempty, positive_integer)
bundle.requirements(remuda, register, positive_integer)
bundle.builtins(remuda, expect.matches_screen, new_pending_handle)
bundle.process(remuda, register, optional_name, optional_type, positive_integer)

-- Everything defined so far is core's; a mod may not replace it (#145).
scope.seal()
