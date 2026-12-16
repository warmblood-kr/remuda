return {
  api = "remuda-module-v1", state_version = 1,
  initialize = function() return {} end,
  hooks = {
    { event = "probe", run = function() remuda.emit("nested") end },
    { event = "probe", run = function() error("visible lifecycle hook error") end },
    { event = "probe", run = function(state) state.called = true end },
  },
  tools = {{ name = "sample_called",
    about = "Read whether the last lifecycle hook ran.",
    run = function(state) return tostring(state.called) end }},
}
