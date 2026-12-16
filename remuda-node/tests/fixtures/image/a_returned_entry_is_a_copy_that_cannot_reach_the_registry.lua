assert(remuda._activate_module("alpha", { api = "remuda-module-v1", state_version = 1,
  initialize = function() return {} end,
  contributes = { p = {{ id = "owned", order = 5, label = "alpha" }} } }))
remuda.contribute("p", "free", { order = 10, label = "free" })
for _, row in ipairs(remuda.contributions("p")) do
  row.entry.order, row.entry.label = -999, "hacked"
end
local list = remuda.contributions("p")
assert(list[1].id == "owned" and list[1].entry.order == 5 and list[1].entry.label == "alpha",
  "an owned entry changed through a returned row")
assert(list[2].id == "free" and list[2].entry.order == 10 and list[2].entry.label == "free",
  "an imperative entry changed through a returned row")
