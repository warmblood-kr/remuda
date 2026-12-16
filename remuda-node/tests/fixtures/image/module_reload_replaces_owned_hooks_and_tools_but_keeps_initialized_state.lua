local initialized = 0
local function declaration(step, tool_name)
  return {
    api = "remuda-module-v1",
    state_version = 1,
    initialize = function()
      initialized = initialized + 1
      return { count = 0 }
    end,
    hooks = {{ event = "probe", run = function(state)
      state.count = state.count + step
    end }},
    tools = {{
      name = tool_name,
      about = "A sufficiently long description for this test tool.",
      run = function(state) return tostring(state.count) end,
    }},
  }
end
assert(remuda._activate_module("sample", declaration(1, "sample_old")))
remuda.emit("probe")
assert(remuda.tools.sample_old() == "1")
assert(remuda._activate_module("sample", declaration(10, "sample_new")))
remuda.emit("probe")
assert(initialized == 1)
assert(remuda.tools.sample_old == nil)
assert(remuda.tools.sample_new() == "11")
assert(#remuda.hooks.probe == 1)
