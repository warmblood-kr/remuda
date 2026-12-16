local remuda, register, current_owner, nonempty, optional_type, array_length = ...

-- An owned, ordered registry (VS Code `contributes`): a host defines a point,
-- extensions fill it. A mod's declared entries are replaced on reload.
local contributions = {}

-- Shallow: nested tables stay shared, but no caller can rewrite a field or
-- `order` of a stored entry, including another mod's owned one.
local function shallow_copy(entry)
  local copy = {}
  for key, value in pairs(entry) do copy[key] = value end
  return copy
end

local function contribution_problem(point, id, entry)
  if not nonempty(point) then return "a contribution needs a point name" end
  if not nonempty(id) then return "a contribution needs an id" end
  if type(entry) ~= "table" then return "a contribution entry must be a table" end
  if not optional_type(entry.order, "number") then return "a contribution order must be a number" end
end

local function check_contribution_owner(point, id, owner, level)
  local existing = contributions[point] and contributions[point][id]
  if existing and existing.owner ~= nil and existing.owner ~= owner then
    error("contribution " .. point .. "/" .. id .. " is owned by mod " .. existing.owner
      .. "; mod " .. tostring(owner or "<outside lifecycle>") .. " cannot replace it", level)
  end
end

function remuda.contribute(point, id, entry)
  local problem = contribution_problem(point, id, entry)
  if problem then error(problem, 2) end
  check_contribution_owner(point, id, current_owner(), 3)
  contributions[point] = contributions[point] or {}
  contributions[point][id] = { owner = current_owner(), entry = shallow_copy(entry) }
end
register("contribute", "Fill an extension point: the same owner can replace its entry; another mod cannot. `entry.order` sorts (default 0).", "contribute(point, id, entry) -> nil")

function remuda.contributions(point)
  local rows = {}
  for id, item in pairs(contributions[point] or {}) do
    rows[#rows + 1] = { id = id, owner = item.owner, entry = shallow_copy(item.entry) }
  end
  table.sort(rows, function(a, b)
    local left, right = a.entry.order or 0, b.entry.order or 0
    if left ~= right then return left < right end
    return a.id < b.id
  end)
  return rows
end
register("contributions", "A point's entries as {id, owner, entry} rows, entry a shallow copy, by entry.order then id.", "contributions(point) -> {{id, owner, entry}...}")

local function remove_contributions(name, keep)
  for _, items in pairs(contributions) do
    for id, item in pairs(items) do
      if item.owner == name and not keep[item] then items[id] = nil end
    end
  end
end

local function validate_entries(name, point, entries)
  local seen = {}
  for index = 1, array_length(entries, "module contributes for " .. tostring(point)) do
    local entry = entries[index]
    local problem = contribution_problem(point, type(entry) == "table" and entry.id or nil, entry)
    if problem then error("module " .. problem, 0) end
    if seen[entry.id] then error("module declares duplicate contribution " .. point .. "/" .. entry.id, 0) end
    seen[entry.id] = true
    check_contribution_owner(point, entry.id, name, 0)
  end
end

local function prepare_contributions(name, candidate)
  local contributes = candidate.contributes or {}
  if type(contributes) ~= "table" then
    error("module contributes must be a table keyed by point", 0)
  end
  for point, entries in pairs(contributes) do
    validate_entries(name, point, entries)
  end
  return contributes
end

local function snapshot_contributions()
  local saved_contributions = {}
  for point, items in pairs(contributions) do
    saved_contributions[point] = {}
    for id, item in pairs(items) do saved_contributions[point][id] = item end
  end
  return saved_contributions
end

local function install_contributions(name, contributes, state)
  local declared_contributions = {}
  for point, entries in pairs(contributes) do
    contributions[point] = contributions[point] or {}
    for _, entry in ipairs(entries) do
      local bound = {}
      for key, field in pairs(entry) do
        bound[key] = type(field) == "function" and function(...) return field(state, ...) end or field
      end
      local contribution = { owner = name, entry = bound }
      contributions[point][entry.id] = contribution
      declared_contributions[#declared_contributions + 1] = contribution
    end
  end
  return declared_contributions
end

local function restore_contributions(name, saved_contributions)
  for point, items in pairs(contributions) do
    local restored = saved_contributions[point] or {}
    for id, item in pairs(items) do
      if item.owner ~= name and restored[id] == nil then restored[id] = item end
    end
    contributions[point] = restored
  end
end

return {
  save = snapshot_contributions,
  prepare = prepare_contributions,
  remove = remove_contributions,
  install = install_contributions,
  restore = restore_contributions,
}
