local remuda, register, owned_values = ...

-- Owner by dynamic extent (hook-design §3): while a lifecycle mod's own code
-- runs (initialize, start, and its declared hooks, tools and schedules), what
-- it registers imperatively is tagged with its name, so reload and rollback
-- can replace it like the declared registrations.
local current_owner = nil

local function with_owner(owner, fn, ...)
  local outer = current_owner
  current_owner = owner
  local result = table.pack(pcall(fn, ...))
  current_owner = outer
  if not result[1] then error(result[2], 0) end
  return table.unpack(result, 2, result.n)
end

-- remuda.db (#778): a mod opens only databases in its own namespace. The
-- native word takes the owner explicitly; only this wrapper may supply it.
local native_db_open = remuda._db_open
remuda._db_open = nil
remuda.db = {}
function remuda.db.open(name, opts)
  local owner = current_owner
  if owner == nil then
    return nil, "no_mod: remuda.db.open works only in a mod's own code (initialize, commands, start, or its hooks, tools and schedules)"
  end
  return native_db_open(owner, name, opts)
end
function remuda.db.capabilities()
  return { must_exist = true, busy_timeout_ms = true, async_work = true }
end
register("db.capabilities", "Report optional remuda.db.open features. A core without this function predates the capability query, so do not assume must_exist is honored.", "db.capabilities() -> table")
register("db.open", "Open (creating if needed, unless opts.must_exist is true) database NAME in the running mod's namespace: <state>/remuda/db/MOD/NAME.db. NAME is a plain identifier. opts may set max_bytes (default 64 MiB, at most 1 GiB), timeout_ms per statement (default 1000, at most 10000), busy_timeout_ms per lock wait (default and maximum 5000), and max_rows per query (default 10000, at most 100000). opts.migrations = true applies the mod's migrations/NAME/NNNN_x.up.sql steps (or pass an array of {name, up, down}); opts.must_exist = true refuses a missing database instead of creating it; see docs/lua.md. The handle has query(sql, params) -> rows, exec(sql, params) -> changes, batch(sql) -> true, limits() and close(); params is an array of nil, boolean, number or string. On current Core versions query_async(sql, params) and transaction_async({{sql=...,params=...}}) return a ticket: poll() returns done, result, reason; cancel() requests cancellation before commit. Pending work uses separate SQLite connections, with bounded workers, transaction size and query results. Failures return nil and a reason starting with no_mod, io, sql, busy, too_large, timeout, too_many_rows, denied (ATTACH, DETACH and most PRAGMAs), migration, too_new, drift, foreign_key or closed. Outside a mod's own code it returns nil, 'no_mod: ...'.", "db.open(name [, opts]) -> db | nil, reason")

local field_owners = {}
-- #145: a lifecycle mod sees `remuda` through a proxy, so its assignments
-- come here. It may create new top-level fields, which it then owns; core's
-- (named in `core_fields` once this file has loaded) and another mod's are
-- refused. A field left by a legacy exec, unowned, is adopted only in the
-- mod's own namespace.
local core_fields = {}
local function in_module_namespace(name, key)
  return key:sub(1, #name + 2) == "_" .. name .. "_" or key:sub(1, #name + 1) == name .. "_"
end

local function check_module_field(name, key)
  if core_fields[key] then
    error("mod " .. name .. " cannot replace remuda." .. key .. ", which core owns", 3)
  end
  local owner = field_owners[key]
  if owner and owner ~= name then
    error("mod " .. name .. " cannot replace remuda." .. key .. ", which mod " .. owner .. " owns", 3)
  end
  -- An unowned field that already exists (left by a legacy exec) is adopted
  -- only in the mod's own namespace, remuda._NAME_* or remuda.NAME_*.
  if not owner and remuda[key] ~= nil and not in_module_namespace(name, key) then
    error("mod " .. name .. " cannot take over remuda." .. key .. ": it may adopt existing fields"
      .. " only under remuda._" .. name .. "_* or remuda." .. name .. "_*", 3)
  end
end

local function set_module_field(name, key, value)
  if type(key) ~= "string" then error("mod " .. name .. " may only set string-named remuda fields", 2) end
  check_module_field(name, key)
  field_owners[key] = value ~= nil and name or nil
  remuda[key] = value
end
remuda._module_set_field = set_module_field

local function remove_fields(name)
  for key, owner in pairs(field_owners) do
    if owner == name then remuda[key], field_owners[key] = nil, nil end
  end
end

local function restore_fields(name, saved)
  remove_fields(name)
  for key, value in pairs(saved) do
    remuda[key], field_owners[key] = value, name
  end
end

return {
  current = function() return current_owner end,
  call = with_owner,
  save = function(name) return owned_values(name, field_owners, remuda) end,
  remove = remove_fields,
  restore = restore_fields,
  seal = function()
    for key in pairs(remuda) do core_fields[key] = true end
  end,
}
