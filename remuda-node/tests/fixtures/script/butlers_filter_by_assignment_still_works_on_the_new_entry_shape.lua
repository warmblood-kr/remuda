local fired = {}
remuda.on("butler-matrix-line", function() fired[#fired + 1] = "legacy" end)
remuda.on("butler-matrix-line", function() fired[#fired + 1] = "grouped" end, { group = "butler", id = "line" })
for _, event in ipairs({ "butler-matrix-line", "butler-matrix-submit" }) do
  local kept = {}
  for _, hook in ipairs(remuda.hooks[event] or {}) do
    if hook.group then kept[#kept + 1] = hook end
  end
  remuda.hooks[event] = kept
end
remuda.emit("butler-matrix-line")
assert(table.concat(fired, ",") == "grouped", table.concat(fired, ","))
local list = remuda.hook_list("butler-matrix-line")
assert(#list == 1 and list[1].id == "line", "hook_list sees the filtered table")
remuda.on("butler-matrix-line", function() fired[#fired + 1] = "again" end, { group = "butler", id = "line" })
fired = {}
remuda.emit("butler-matrix-line")
assert(table.concat(fired, ",") == "again", "id replace works after a hand filter")
