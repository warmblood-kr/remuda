local function declaration(id)
  return { api = "remuda-module-v1", state_version = 1,
    initialize = function() return {} end,
    contributes = { p = {{ id = id }} } }
end
assert(remuda._activate_module("guest", declaration("old")))
local ok, _, _, rollback = remuda._activate_module("guest", declaration("new"))
assert(ok and remuda.contributions("p")[1].id == "new")
rollback()
local list = remuda.contributions("p")
assert(#list == 1 and list[1].id == "old" and list[1].owner == "guest", "rollback restores")
