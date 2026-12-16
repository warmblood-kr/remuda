return {
  api = 'remuda-module-v1', state_version = 1,
  initialize = function() return {starts = 0} end,
  start = function(state) state.starts = state.starts + 1 end,
  resume = function() end,
  source_refresh_ready = function(state) if state.busy then return "test workflow is busy" end end,
  commands = function(state)
    remuda.sample_state = state
    remuda.exec('sample/helper')
    remuda.extension_command('sample', function() return remuda.sample_value .. ':' .. state.starts end)
  end,
}
