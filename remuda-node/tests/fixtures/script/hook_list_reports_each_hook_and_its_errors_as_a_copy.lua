remuda.on("e", function() error("first") end, { group = "g", id = "bad", depth = 5 })
remuda.on("e", function() end)
remuda.on("other", function() end)
remuda.emit("e")
remuda.emit("e")

local list = remuda.hook_list("e")
assert(#list == 2, "only the asked event")
local bad = list[2]
assert(bad.event == "e" and bad.group == "g" and bad.id == "bad" and bad.depth == 5)
assert(bad.errors == 2, "errors counted per hook: " .. tostring(bad.errors))
assert(tostring(bad.last_error):find("first", 1, true), tostring(bad.last_error))
assert(type(bad.src) == "string" and bad.src ~= "", "src names where the hook was defined")
assert(list[1].errors == 0 and list[1].depth == 0)
local all = remuda.hook_list()
assert(#all == 4, "no event means every event, including the built-in session_output hook")
local found_output_hook = false
for _, hook in ipairs(all) do
  if hook.event == "session_output" and hook.group == "remuda.expect" then
    found_output_hook = true
  end
end
assert(found_output_hook, "remuda.expect installs its session_output hook")

bad.errors, bad.fn = 99, nil
assert(remuda.hook_list("e")[2].errors == 2, "hook_list hands out copies")
assert(list[1].fn == nil, "copies never expose the callback")
