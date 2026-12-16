return {
  api = "remuda-module-v1", state_version = 1,
  initialize = function() return {} end,
  commands = function()
    remuda.extension_command("sample-cmd", function() return "ready" end)
  end,
  start = function()
    remuda.on("start_probe", function() end)
    remuda.schedule({ every = 60, run = function() end })
    if remuda._sample_test_fail_start then
      remuda._sample_test_fail_start = false
      error("deferred start failed")
    end
  end,
  stop = function()
    remuda.emit("stop_probe")
  end,
}
