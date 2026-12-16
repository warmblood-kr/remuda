return { api = "remuda-module-v1", state_version = 1,
initialize = function() return { starts = 0, stops = 0 } end,
start = function(state)
  state.starts = state.starts + 1
  remuda.emit("order", "old-start" .. state.starts)
  if state.starts > 1 then error("previous restart failed") end
end,
stop = function(state)
  state.stops = state.stops + 1
  remuda.emit("order", "old-stop" .. state.stops)
end,
hooks = {{ event = "ping", run = function() remuda.emit("order", "old-hook") end }} }
