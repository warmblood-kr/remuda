remuda.extension_command("sample", function(args, caller)
  if args[1] == "-" then return caller.stdin or "<missing>" end
  if args[1] == "y" then
    return table.concat(args, "|") .. "|" .. (caller.stdin == nil and "no-stdin" or "stdin-set")
  end
  if args[1] == "bytes" then
    local bytes = {}
    for i = 1, #caller.stdin do bytes[#bytes + 1] = tostring(string.byte(caller.stdin, i)) end
    return table.concat(bytes, ",")
  end
  return caller.stdin == nil and "<nil>" or "unexpected stdin"
end)
