local remuda, register, deps = ...
local scope, nonempty, optional_type = deps.scope, deps.nonempty, deps.optional_type
local sorted_keys, insert_by_depth = deps.sorted_keys, deps.insert_by_depth

-- advice: nadvice semantics on a function stored at a named path under
-- `remuda` (hook-design §2). The first `advise` keeps the slot's function as
-- the base and installs a trampoline; the chain runs by depth, -100
-- outermost. Locals have no address, so they are not advisable.
local advised = {} -- path -> { base, trampoline, list }
local ADVICE_KINDS = {
  around = function(fn, next, ...) return fn(next, ...) end,
  before = function(fn, next, ...) fn(...) return next(...) end,
  after = function(fn, next, ...)
    local result = table.pack(next(...))
    fn(...)
    return table.unpack(result, 1, result.n)
  end,
  override = function(fn, _, ...) return fn(...) end,
  filter_args = function(fn, next, ...) return next(fn(...)) end,
  filter_return = function(fn, next, ...) return fn(next(...)) end,
  before_while = function(fn, next, ...)
    local ok = fn(...)
    if not ok then return ok end
    return next(...)
  end,
  before_until = function(fn, next, ...)
    local early = fn(...)
    if early then return early end
    return next(...)
  end,
}

local function advice_slot(path)
  if type(path) ~= "string" or not path:match("^remuda%.[%w_%.]+$") then
    error("an advice path names a function under `remuda`, e.g. remuda._butler_notify", 3)
  end
  local parent, key = remuda, nil
  local rest = path:sub(#"remuda." + 1)
  for part in rest:gmatch("[^.]+") do
    if key ~= nil then
      parent = parent[key]
      if type(parent) ~= "table" then error("no table at " .. path, 3) end
    end
    key = part
  end
  return parent, key
end

local function run_chain(path, entry, index, ...)
  local advice = entry.list[index]
  if not advice then return entry.base(...) end
  local next = function(...) return run_chain(path, entry, index + 1, ...) end
  local result = table.pack(pcall(ADVICE_KINDS[advice.how], advice.fn, next, ...))
  if result[1] then return table.unpack(result, 2, result.n) end
  local err = result[2]
  if type(err) == "string" then
    err = err .. "\n<- advice " .. advice.id .. " (" .. advice.how .. ", depth " .. advice.depth
      .. ") on " .. path .. (advice.owner and (" [" .. advice.owner .. "]") or "")
  end
  error(err, 0)
end

-- Each installed trampoline runs a frozen copy of the chain and base it was
-- built from (Emacs-like). A caller that captured an older trampoline, such
-- as the `local orig = remuda.f; function remuda.f(...) return orig(...) end`
-- idiom, runs that older composition instead of recursing into the new one.
local trampolines = setmetatable({}, { __mode = "k" })
local function compose(path, entry)
  local frozen = { base = entry.base, list = { table.unpack(entry.list) } }
  local trampoline = function(...) return run_chain(path, frozen, 1, ...) end
  trampolines[trampoline] = true
  entry.trampoline = trampoline
  return trampoline
end

-- Put a trampoline back in the slot, adopting a function that replaced it as
-- the new base: a mod that redefines an advised function keeps its advice,
-- as `defalias` respects advice. One of our own trampolines is never adopted.
local function reattach(path, entry)
  local parent, key = advice_slot(path)
  local current = parent[key]
  if current == entry.trampoline then return end
  if current == nil then -- the function is gone, and its advice with it
    advised[path] = nil
    return
  end
  if type(current) == "function" and not trampolines[current] then entry.base = current end
  parent[key] = compose(path, entry)
end
function remuda._advice_reattach()
  for path, entry in pairs(advised) do pcall(reattach, path, entry) end
end
register("_advice_reattach", "Re-install advice trampolines over redefined functions. Called after each mod load.", "_advice_reattach() -> nil")

local function validate_advice(how, fn, opts)
  if not ADVICE_KINDS[how] then error("unknown advice kind " .. tostring(how), 3) end
  if type(fn) ~= "function" then error("advice needs a function", 3) end
  if not nonempty(opts.id) then error("advice needs an id", 3) end
  if not optional_type(opts.depth, "number") then error("an advice depth must be a number", 3) end
end

local function remove_advice_id(list, id)
  for i = #list, 1, -1 do
    if list[i].id == id then table.remove(list, i) end
  end
end

function remuda.advise(path, how, fn, opts)
  opts = opts or {}
  local parent, key = advice_slot(path)
  validate_advice(how, fn, opts)
  local entry = advised[path]
  if not entry then
    if type(parent[key]) ~= "function" then error("no function at " .. path .. " to advise", 2) end
    entry = { list = {} }
    entry.base = parent[key]
    advised[path] = entry
  end
  remove_advice_id(entry.list, opts.id)
  local advice = { id = opts.id, how = how, fn = fn, depth = opts.depth or 0, owner = scope.current() }
  insert_by_depth(entry.list, advice)
  entry.trampoline = nil -- the chain changed: always compose afresh
  reattach(path, entry)
end
register("advise", "Wrap the function at a `remuda.*` path. `how`: around|before|after|override|filter_args|filter_return|before_while|before_until. `opts`: `id` (required; same id replaces), `depth` (-100 outermost).", "advise(path, how, fn, opts) -> nil")

function remuda.unadvise(path, id)
  local entry = advised[path]
  if not entry then return end
  remove_advice_id(entry.list, id)
  local parent, key = advice_slot(path)
  if #entry.list == 0 then
    if trampolines[parent[key]] then parent[key] = entry.base end
    advised[path] = nil
  elseif trampolines[parent[key]] then
    parent[key] = compose(path, entry)
  end
end
register("unadvise", "Remove the advice with this id from a path; the last one removed restores the original.", "unadvise(path, id) -> nil")

function remuda.advice_member(path, id)
  for _, advice in ipairs(advised[path] and advised[path].list or {}) do
    if advice.id == id then return true end
  end
  return false
end
register("advice_member", "Whether advice with this id is on a path.", "advice_member(path, id) -> boolean")

function remuda.advice_list(path)
  local paths = sorted_keys(advised, path)
  local rows = {}
  for _, name in ipairs(paths) do
    for _, advice in ipairs(advised[name].list) do
      rows[#rows + 1] = { path = name, id = advice.id, how = advice.how, depth = advice.depth, owner = advice.owner }
    end
  end
  return rows
end
register("advice_list", "Copies of the advice on one path or all, outermost first.", "advice_list(path?) -> {{path, id, how, depth, owner}...}")

-- For the module loader: every advice entry, to restore after a failed
-- start; and dropping one owner's advice on reload.
local function snapshot_advice()
  local saved = {}
  for path, entry in pairs(advised) do
    saved[path] = { entry = entry, base = entry.base, list = { table.unpack(entry.list) } }
  end
  return saved
end
local function restore_advice(saved)
  for path in pairs(advised) do
    if not saved[path] then
      local list = advised[path].list
      for i = #list, 1, -1 do remuda.unadvise(path, list[i].id) end
    end
  end
  for path, snap in pairs(saved) do
    snap.entry.base, snap.entry.list = snap.base, snap.list
    advised[path] = snap.entry
    -- Install the restored composition outright: the slot may hold the
    -- failed start's trampoline, which must not become the base.
    local found, parent, key = pcall(advice_slot, path)
    if found then parent[key] = compose(path, snap.entry) end
  end
end

local function remove_advice(name, declared_advice)
  for path, entry in pairs(advised) do
    for index = #entry.list, 1, -1 do
      local advice = entry.list[index]
      if advice.owner == name and not declared_advice[advice] then
        remuda.unadvise(path, advice.id)
      end
    end
  end
end

local function check_advice_target(path)
  local found, parent, key = pcall(advice_slot, path)
  if not found or type(parent[key]) ~= "function" then
    error("module advice path " .. tostring(path) .. " holds no function", 0)
  end
end

local function record_advice(name, activation, declared_advice, advice_count)
  for index = 1, advice_count do
    local declared = declared_advice[index]
    local entry = advised[declared.path]
    for _, advice in ipairs(entry and entry.list or {}) do
      if advice.owner == name and advice.id == declared.id then
        activation.advice[#activation.advice + 1] = advice
        break
      end
    end
  end
end

return {
  save = snapshot_advice,
  remove = remove_advice,
  restore = restore_advice,
  record = record_advice,
  supports = function(how) return ADVICE_KINDS[how] ~= nil end,
  check_target = check_advice_target,
}
