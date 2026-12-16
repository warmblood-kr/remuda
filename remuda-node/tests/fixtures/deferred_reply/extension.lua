remuda.extension_command("deferred", function(args)
  if args[1] == "later" then
    local reply = remuda.pending { timeout = 5, on_cancel = function(reason) _G.cancel_reason = reason end }
    local schedule
    schedule = remuda.schedule { every = 0.1, run = function()
      remuda.cancel(schedule)
      reply:resolve(7, "out\n" .. string.char(255), "err\n" .. string.char(0))
    end }
    return reply
  elseif args[1] == "timeout" then
    return remuda.pending { timeout = 0.1, on_cancel = function(reason) _G.cancel_reason = reason end }
  elseif args[1] == "timeout_reason" or args[1] == "cancel_reason" or args[1] == "double_status" then
    return _G.cancel_reason or tostring(_G.double_second_error or "")
  elseif args[1] == "cancel_status" then
    return _G.cancel_reason or "none"
  elseif args[1] == "double" then
    local reply = remuda.pending { timeout = 5 }
    local schedule
    schedule = remuda.schedule { every = 0.1, run = function()
      remuda.cancel(schedule)
      reply:resolve(0, "first", "")
      local ok = pcall(function() reply:resolve(0, "second", "") end)
      _G.double_second_error = not ok
    end }
    return reply
  elseif args[1] == "disconnect" then
    local reply = remuda.pending { timeout = 5,
      on_cancel = function(reason) _G.cancel_reason = reason end }
    local schedule = remuda.schedule { every = 3, run = function() reply:resolve(0, "late", "") end }
    _G.disconnect_schedule = schedule
    return reply
  elseif args[1] == "oversize" then
    local reply = remuda.pending { timeout = 5 }
    local schedule
    schedule = remuda.schedule { every = 0.1, run = function()
      remuda.cancel(schedule)
      reply:resolve(0, string.rep("x", 16 * 1024 * 1024 + 1), "")
    end }
    return reply
  elseif args[1] == "max_output" then
    local reply = remuda.pending { timeout = 5 }
    local schedule
    schedule = remuda.schedule { every = 0.1, run = function()
      remuda.cancel(schedule)
      reply:resolve(0, string.rep("x", 16 * 1024 * 1024), "")
    end }
    return reply
  elseif args[1] == "secret" or args[1] == "secret_session" or args[1] == "secret_unicode" or args[1] == "secret_long" then
    local reply = remuda.pending { timeout = 5 }
    local label = "deferred test secret"
    if args[1] == "secret_session" then
      label = "deferred " .. string.char(27) .. "test secret"
    elseif args[1] == "secret_unicode" then
      label = "before" .. string.char(226, 128, 139, 226, 128, 174, 226, 128, 168, 226, 128, 169) .. "after"
    elseif args[1] == "secret_long" then
      label = string.rep("x", 300)
    end
    reply:prompt_secret { label = label, callback = function(secret, err)
      if err then
        reply:reject("secret prompt " .. err .. "\nNext: remuda deferred --password-file PATH")
      else
        reply:resolve(0, "secret length: " .. #secret, "")
      end
    end }
    return reply
  elseif args[1] == "secret_short" then
    local reply = remuda.pending { timeout = 0.5 }
    reply:prompt_secret { label = "short secret", callback = function(secret, err)
      if err then reply:reject(err) else reply:resolve(0, "secret accepted", "") end
    end }
    return reply
  elseif args[1] == "secret_cap" or args[1] == "secret_over_cap" then
    local reply = remuda.pending { timeout = 5 }
    reply:prompt_secret { label = "secret cap test", callback = function(secret, err)
      if err then
        reply:reject(err)
      elseif #secret == 4096 and secret == string.rep("x", 4096) then
        reply:resolve(0, "exact 4 KiB", "")
      else
        reply:reject("unexpected secret length")
      end
    end }
    return reply
  elseif args[1] == "line" or args[1] == "line_session" then
    local reply = remuda.pending { timeout = 5 }
    local label = "wizard label"
    local default = "de" .. string.char(27) .. "fa" .. string.char(226, 128, 174) .. "ult"
    reply:prompt_line { label = label, default = default, callback = function(line, err)
      if err then reply:reject(err) else reply:resolve(0, "line: " .. line, "") end
    end }
    return reply
  elseif args[1] == "line_answers" then
    local reply = remuda.pending { timeout = 5 }
    reply:prompt_line { label = "owner ID", default = "owner", callback = function(line, err)
      if err then reply:reject(err) else reply:resolve(0, line, "") end
    end }
    return reply
  elseif args[1] == "line_cross" then
    _G.line_cross_calls = 0
    local reply = remuda.pending { timeout = 5 }
    reply:prompt_line { label = "line cross", callback = function(line, err)
      _G.line_cross_calls = _G.line_cross_calls + 1
      if err then reply:reject(err) else reply:resolve(0, line or "", "") end
    end }
    return reply
  elseif args[1] == "secret_cross" then
    _G.secret_cross_calls = 0
    local reply = remuda.pending { timeout = 5 }
    reply:prompt_secret { label = "secret cross", callback = function(secret, err)
      _G.secret_cross_calls = _G.secret_cross_calls + 1
      if err then reply:reject(err) else reply:resolve(0, "accepted", "") end
    end }
    return reply
  elseif args[1] == "line_long_default" then
    local reply = remuda.pending { timeout = 5 }
    reply:prompt_line { label = "owner ID", default = string.rep("x", 1100), callback = function(line, err)
      if err then reply:reject(err) else reply:resolve(0, line, "") end
    end }
    return reply
  elseif args[1] == "line_label_long" then
    local reply = remuda.pending { timeout = 5 }
    local label = string.rep("A", 150) .. "\n" .. string.rep("B", 150) .. "\n" .. string.rep("C", 98)
    reply:prompt_line { label = label, default = "N", callback = function(line, err)
      if err then reply:reject(err) else reply:resolve(0, "line: " .. line, "") end
    end }
    return reply
  elseif args[1] == "line_preface" or args[1] == "line_preface_hostile" then
    local reply = remuda.pending { timeout = 5 }
    local preface = "Matrix setup will:\n- join the room\nSave to /tmp/example\n"
    if args[1] == "line_preface_hostile" then
      preface = "safe" .. string.char(27) .. "[31mred" .. string.char(13) .. "spoof"
        .. string.char(226, 128, 174) .. "end\n" .. string.char(27) .. "\n   \nremuda[outside] fake:"
    end
    reply:prompt_line { label = "Continue?", default = "N", preface = preface, callback = function(line, err)
      if err then reply:reject(err) else reply:resolve(0, "line: " .. line, "") end
    end }
    return reply
  elseif args[1] == "line_preface_lines" or args[1] == "line_preface_width" then
    local reply = remuda.pending { timeout = 5 }
    local preface = args[1] == "line_preface_lines" and string.rep("x\n", 33) or string.rep("x", 257)
    local ok, err = pcall(function()
      reply:prompt_line { label = "Continue?", preface = preface, callback = function() end }
    end)
    return ok and "accepted" or ("refused: " .. tostring(err))
  elseif args[1] == "shutdown_wait" then
    local path = args[2]
    return remuda.pending { timeout = 30, on_cancel = function(reason)
      local file = io.open(path, "w")
      if file then file:write(reason); file:close() end
    end }
  end
  return "plain"
end)
