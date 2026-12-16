local v1 = {
  api = "remuda-module-v1", state_version = 1,
  initialize = function() return { nested = { count = 4 } } end,
  hooks = {{ event = "probe", run = function(state)
    state.nested.count = state.nested.count + 1
  end }},
}
assert(remuda._activate_module("sample", v1))
local v2 = {
  api = "remuda-module-v1", state_version = 2,
  initialize = function() error("must not initialize on reload") end,
  migrations = {[1] = function(state)
    state.nested.count = state.nested.count + 10
    return { total = state.nested.count }
  end},
  hooks = {{ event = "probe", run = function(state)
    state.total = state.total + 1
    remuda._observed_total = state.total
  end }},
}
assert(remuda._activate_module("sample", v2))
local broken = {
  api = "remuda-module-v1", state_version = 3,
  initialize = function() return {} end,
  migrations = {[2] = function(state)
    state.total = -1
    error("migration failed")
  end},
  hooks = {},
}
local ok = pcall(remuda._activate_module, "sample", broken)
assert(not ok)
remuda.emit("probe")
assert(remuda._observed_total == 15)
assert(#remuda.hooks.probe == 1)
