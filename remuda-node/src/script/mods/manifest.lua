-- Prepare every declaration before stopping the live version.
local checks, registries, mod_state = ...
local nonempty, positive_integer = checks.nonempty, checks.positive_integer
local optional_type, array_length = checks.optional_type, checks.array_length
local tool_registry, scheduler = registries.tools, registries.schedules
local advice_registry, points = registries.advice, registries.contributions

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

return function(name, candidate)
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
  return {
    version = version, timeout_ms = timeout_ms, migrations = migrations,
    hooks = hooks, hook_count = hook_count,
    tools = tools, prepared_tools = prepared_tools, tool_names = tool_names,
    schedules = schedules, schedule_count = schedule_count,
    advice = declared_advice, advice_count = advice_count,
    contributions = contributes,
  }
end
