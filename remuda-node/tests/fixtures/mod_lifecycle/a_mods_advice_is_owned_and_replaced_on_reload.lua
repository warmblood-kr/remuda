return {
  api = "remuda-module-v1", state_version = 1,
  initialize = function() return { calls = 0 } end,
  start = function()
    remuda.advise("remuda._adv_host", "around", function(orig, x) return "i(" .. orig(x) .. ")" end, { id = "imp", depth = 10 })
  end,
  advice = {{ path = "remuda._adv_host", how = "around", id = "decl", run = function(state, orig, x)
    state.calls = state.calls + 1
    return "d" .. state.calls .. "(" .. orig(x) .. ")"
  end }},
}
