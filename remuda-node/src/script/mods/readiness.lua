-- Observe the active version without starting it or changing registrations.
local remuda, register, modules = ...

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

-- `remuda reload` asks every active mod before it hands the daemon over.
-- daemon_reload_ready(state) returns nil when a reload is fine now, or a
-- reason; a mod without it never blocks. One line per mod that says no.
function remuda._daemon_reload_check(require_readiness)
  local names = {}
  for name, module in pairs(modules) do
    if not module.stopped and (require_readiness or module.daemon_reload_ready) then
      names[#names + 1] = name
    end
  end
  table.sort(names)
  local busy = {}
  for _, name in ipairs(names) do
    local module = modules[name]
    local ok, reason
    if module.daemon_reload_ready then
      ok, reason = pcall(module.daemon_reload_ready, module.state)
    else
      ok, reason = true, "does not declare daemon_reload_ready"
    end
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

-- The release belongs to the active lifecycle transaction, so an install on
-- disk, command discovery, or a rolled-back start cannot advance it.
function remuda._module_running_version(name)
  local module = modules[name]
  if not module or module.stopped or (module.start and not module.started) then return "" end
  return module.release or ""
end

register("_module_running_version", "Internal release of the currently executing module.", "_module_running_version(name) -> string")
