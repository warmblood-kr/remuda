remuda.extension_command("prompt_exit", function(args)
  assert(args[1] == "wait" or args[1] == "secret")
  local reply = remuda.pending { timeout = 30 }
  if args[1] == "secret" then
    reply:prompt_secret { label = "wizard prompt", callback = function(value, err)
      if err then reply:reject(tostring(err) .. "\nNext: rerun remuda prompt_exit")
      else reply:resolve(0, "answer: " .. (value or ""), "") end
    end }
  else
    reply:prompt_line { label = "wizard prompt", callback = function(value, err)
      if err then reply:reject(tostring(err) .. "\nNext: rerun remuda prompt_exit")
      else reply:resolve(0, "answer: " .. (value or ""), "") end
    end }
  end
  return reply
end)
