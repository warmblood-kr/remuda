local name, first_id = remuda.session.new("taken", {})
local ok, failure, leaked_id = pcall(function()
  return remuda.session.new("taken", {})
end)
assert(not ok and tostring(failure):find("name taken", 1, true),
  "a collision must stay an error: " .. tostring(failure))
assert(leaked_id == nil, "a collision must not return an instance id")
for _, row in ipairs(remuda.session.list()) do
  if row.name == name then
    assert(row.instance_id == first_id, "a collision must not replace the live session")
  end
end
