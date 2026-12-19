local with_owner, positive_integer = ...

local scalar = {["nil"] = true, boolean = true, number = true, string = true}
local function clone_module_state(value, seen)
  local kind = type(value)
  if scalar[kind] then return value end
  if kind ~= "table" then
    error("module state migrations only support plain tables and scalar values", 0)
  end
  if getmetatable(value) ~= nil then
    error("module state migrations cannot clone tables with metatables", 0)
  end
  if seen[value] then return seen[value] end
  local copy = {}
  seen[value] = copy
  for key, item in pairs(value) do
    copy[clone_module_state(key, seen)] = clone_module_state(item, seen)
  end
  return copy
end

local function module_migrations(candidate, version)
  local migrations = candidate.migrations or {}
  if type(migrations) ~= "table" then
    error("module migrations must be a table keyed by prior state version", 0)
  end
  for from, migrate in pairs(migrations) do
    if not positive_integer(from, version - 1)
      or type(migrate) ~= "function" then
      error("module migrations must map prior versions to functions", 0)
    end
  end
  return migrations
end

local function module_state_for(name, candidate, previous, migrations, version)
  local state
  if previous == nil then
    state = with_owner(name, candidate.initialize)
    if type(state) ~= "table" then
      error("module initialize must return a state table", 0)
    end
  else
    if version < previous.version then
      error("module state_version cannot move backwards", 0)
    end
    state = previous.state
    for from = previous.version, version - 1 do
      local migrate = migrations[from]
      if type(migrate) ~= "function" then
        error("module is missing migration from state version " .. from, 0)
      end
      local migrated = migrate(clone_module_state(state, {}))
      if type(migrated) ~= "table" then
        error("module migration must return a state table", 0)
      end
      state = migrated
    end
  end
  return state
end

return { migrations = module_migrations, prepare = module_state_for }
