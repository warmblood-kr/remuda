return {
  api = "remuda-module-v1", state_version = 2,
  initialize = function() return { called = false } end,
  migrations = {[1] = function(state)
    state.count = state.count + 100
    return state
  end},
  hooks = {{ event = "probe", run = function(state)
    state.count = state.count + 20
  end }},
  tools = {{ name = "sample_status",
    about = "Read the persistent state for this test mod.",
    run = function(state) return tostring(state.count) end }},
}
