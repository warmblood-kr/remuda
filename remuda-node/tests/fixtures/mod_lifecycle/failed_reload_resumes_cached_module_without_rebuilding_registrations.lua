local loaded = false
local function load()
  if loaded then return end
  loaded = true
  remuda._sample_value = "old"
  remuda.extension_command("sample-cmd", function() return remuda._sample_value end)
  remuda.on("probe", function() remuda.emit("old_hook") end)
end
return { api = "remuda-module-v1", state_version = 1,
  initialize = function() return {} end,
  commands = load, start = load,
  source_refresh_ready = function() end,
  stop = function() remuda.emit("resource", false) end,
  resume = function()
    if remuda._sample_fail_resume then error("resume failed") end
    remuda.emit("resource", true)
  end,
  schedules = {{ every = 1, run = function() remuda.emit("old_tick") end }} }
