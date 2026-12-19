-- One transaction across the registries. Rust runs commands and start and
-- holds the returned rollback until both callbacks have succeeded.
local remuda, register, registries, runtime = ...
local keymaps, scope, extensions = registries.keymaps, registries.fields, registries.commands
local tool_registry, scheduler = registries.tools, registries.schedules
local hook_registry, advice_registry = registries.hooks, registries.advice
local points, with_owner = registries.contributions, scope.call
local prepare_manifest, mod_state, nonempty = runtime.prepare, runtime.state, runtime.nonempty
local cancel_owner_timers, registration_set = runtime.cancel_timers, runtime.registration_set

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

local empty_activation = {schedules = {}}
local function snapshot_registrations(name, tool_names, previous)
  return {
    keys = keymaps and keymaps.save(name),
    advice = advice_registry.save(),
    fields = scope.save(name),
    hooks = hook_registry.save(),
    tools = tool_registry.save(name, tool_names, previous),
    schedules = scheduler.save(name, previous),
    contributions = points.save(),
    commands = extensions.save(name),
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

local function new_activation(name, candidate, state, plan, schedule_handles, declared_contributions)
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
    version = plan.version,
    state = state,
    tools = plan.tool_names,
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
    timeout_ms = plan.timeout_ms,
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

local function activate_candidate(name, candidate, commands_only, release)
  local plan = prepare_manifest(name, candidate)
  local previous = modules[name]
  local state = mod_state.prepare(name, candidate, previous, plan.migrations, plan.version)

  -- A user may now own a key that removing this mod would expose.
  if previous and keymaps then keymaps.check_drop(name) end

  -- Stop the previous activation while it still owns its registrations and
  -- before the replacement's start can run. A cleanup error is diagnostic,
  -- not a reason to prevent reload.
  stop_module_activation(name, previous)
  cancel_owner_timers(name)

  -- Snapshot what this activation replaces, so a failing `start` can put the
  -- previous activation back (#129). State mutated by that `start` stays.
  local saved = snapshot_registrations(name, plan.tool_names, previous)

  -- Everything the mod owns goes: its reserved group (declared hooks) and
  -- whatever it registered imperatively in its own extent.
  local group = "remuda-module:" .. name
  local function owned(hook) return hook.group == group or hook.owner == name end
  replace_bindings(name, plan.advice, plan.advice_count, state)
  hook_registry.remove(owned)
  tool_registry.unregister(name, previous)
  hook_registry.install(name, group, plan.hooks, plan.hook_count, state)
  tool_registry.install(name, plan.tools, plan.prepared_tools, state)
  for _, handle in ipairs((previous or empty_activation).schedules) do
    remuda.cancel(handle)
  end
  points.remove(name, {})
  local declared_contributions = points.install(name, plan.contributions, state)
  local schedule_handles = scheduler.install(name, plan.schedules, plan.schedule_count, state)
  local activation = new_activation(name, candidate, state, plan, schedule_handles, declared_contributions)
  advice_registry.record(name, activation, plan.advice, plan.advice_count)
  activation.release = release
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
function remuda._activate_module(name, candidate, reactivate, commands_only, release)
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
  return activate_candidate(name, candidate, commands_only, release)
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

return modules
