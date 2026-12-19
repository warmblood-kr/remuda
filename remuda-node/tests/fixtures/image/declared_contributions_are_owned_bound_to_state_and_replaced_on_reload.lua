local function declaration(ids)
  local entries = {}
  for i, id in ipairs(ids) do
    entries[i] = { id = id, order = i, run = function(state, x) return state.tag .. ":" .. x end }
  end
  return { api = "remuda-module-v1", state_version = 1,
    initialize = function() return { tag = "s" } end,
    contributes = { ["host.command"] = entries } }
end
remuda.contribute("host.command", "foreign", { order = 99 })
assert(remuda._activate_module("guest", declaration({ "one", "two" })))
local list = remuda.contributions("host.command")
assert(#list == 3 and list[1].id == "one" and list[1].owner == "guest")
assert(list[1].entry.run("x") == "s:x", "function fields are bound to state")
assert(list[3].id == "foreign" and list[3].owner == nil)

assert(remuda._activate_module("guest", declaration({ "three" })))
local ids = {}
for i, item in ipairs(remuda.contributions("host.command")) do ids[i] = item.id end
assert(table.concat(ids, ",") == "three,foreign", "reload replaces only its own: " .. table.concat(ids, ","))
