local mark = {}
return {
  api = "remuda-module-v1",
  state_version = 1,
  initialize = function() return {} end,
  start = function() captures[generation] = mark end,
}
