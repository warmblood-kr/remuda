return {
  api = "remuda-module-v1", state_version = 1,
  initialize = function() return { starts = 0, ticks = 0 } end,
  start = function(state) state.starts = state.starts + 1 end,
  schedules = {{ name = "sample_tick", every = 1, run = function(state)
    state.ticks = state.ticks + 1
  end }},
  tools = {{ name = "sample_counts",
    about = "Read this module's start and tick counts.",
    run = function(state) return state.starts .. ":" .. state.ticks end }},
}
