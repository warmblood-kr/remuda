remuda.fired_a, remuda.fired_b = 0, 0
remuda.on("tick", function() remuda.fired_a = remuda.fired_a + 1 end, { group = "a" })
remuda.on("tick", function() remuda.fired_b = remuda.fired_b + 1 end, { group = "b" })

remuda.emit("tick")
remuda.emit("tick")
assert(remuda.fired_a == 2, "group a must fire on every emit before clearing")
assert(remuda.fired_b == 2, "group b must fire on every emit before clearing")

remuda.clear_hooks({ group = "a" })
remuda.emit("tick")
remuda.emit("tick")
assert(remuda.fired_a == 2, "a cleared group must not fire again")
assert(remuda.fired_b == 4, "an untouched group must keep firing")

local ok = pcall(remuda.clear_hooks, {})
assert(not ok, "clear_hooks must refuse to run with no group")
