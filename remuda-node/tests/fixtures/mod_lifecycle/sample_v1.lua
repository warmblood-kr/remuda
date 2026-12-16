return {
  api = "remuda-module-v1", state_version = 1,
  initialize = function() return { count = 0 } end,
  hooks = {{ event = "probe", run = function(state)
    state.count = state.count + 1
  end }},
  tools = {{ name = "sample_status",
    about = "Read the persistent state for this test mod.",
    run = function(state) return tostring(state.count) end }},
}
