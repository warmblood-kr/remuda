return {
  api = "remuda-module-v1", state_version = 1,
  initialize = function() return { hooks = 0 } end,
  hooks = {{ event = "probe", run = function(state) state.hooks = state.hooks + 1 end }},
  schedules = {{ name = "sample_tick", every = 1, run = function() end }},
  tools = {
    { name = "sample_old", about = "Report the old activation hook count.", run = function(state) return "old:" .. state.hooks end },
    { name = "sample_kept", about = "Report which activation owns this tool.", run = function() return "old" end },
  },
}
