return {
  api = "remuda-module-v1", state_version = 1,
  initialize = function() return { starts = 0, commands = 0 } end,
  commands = function(state)
    state.commands = state.commands + 1
    remuda.extension_command("sample-cmd", function()
      return state.commands .. ":" .. state.starts
    end)
  end,
  start = function(state)
    assert(state.commands == 1, "commands must run before start")
    state.starts = state.starts + 1
  end,
}
