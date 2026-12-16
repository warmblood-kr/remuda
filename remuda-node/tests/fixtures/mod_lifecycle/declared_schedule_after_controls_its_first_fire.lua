return {
  api = "remuda-module-v1", state_version = 1,
  initialize = function() return { ticks = 0 } end,
  schedules = {{ every = 10, after = 5, run = function(state)
    state.ticks = state.ticks + 1
  end }},
  tools = {{ name = "sample_ticks",
    about = "Read the declared schedule tick count.",
    run = function(state) return tostring(state.ticks) end }},
}
