local callback = function() end
local ok, err = pcall(remuda.after, 0.009, callback)
local message = tostring(err)
assert(not ok and message:find("0.01 and 86400", 1, true), message)
ok, err = pcall(remuda.every, 0.009, callback)
message = tostring(err)
assert(not ok and message:find("0.01 and 86400", 1, true), message)
ok, err = pcall(remuda.after, 86401, callback)
message = tostring(err)
assert(not ok and message:find("0.01 and 86400", 1, true), message)
ok, err = pcall(remuda.every, 86401, callback)
message = tostring(err)
assert(not ok and message:find("0.01 and 86400", 1, true), message)
local handles = {}
for index = 1, 1024 do
  handles[index] = remuda.after(86400, callback)
end
ok, err = pcall(remuda.after, 86400, callback)
message = tostring(err)
assert(not ok and message:find("1024 live timers", 1, true), message)
for _, handle in ipairs(handles) do handle:cancel() end
return "caps-ok"
