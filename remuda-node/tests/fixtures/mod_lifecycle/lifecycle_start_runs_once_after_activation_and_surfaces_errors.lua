return {
  api = "remuda-module-v1", state_version = 1,
  initialize = function() return { starts = 0, hooks = 0 } end,
  start = function(state)
    state.starts = state.starts + 1
    remuda.emit("start_probe")
  end,
  hooks = {{ event = "start_probe", run = function(state)
    state.hooks = state.hooks + 1
  end }},
  tools = {{ name = "sample_start_count",
    about = "Read how often this module started.",
    run = function(state) return state.starts .. ":" .. state.hooks end }},
}
