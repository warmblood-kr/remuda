local ran = {}
local function mark(tag) return function() ran[#ran + 1] = tag end end
remuda.on("d", mark("zero-a"))
remuda.on("d", mark("late"), { depth = 90 })
remuda.on("d", mark("early"), { depth = -50 })
remuda.on("d", mark("zero-b"))
remuda.emit("d")
assert(table.concat(ran, ",") == "early,zero-a,zero-b,late", table.concat(ran, ","))

ran = {}
remuda.on("r", mark("v1"), { group = "g", id = "x" })
remuda.on("r", mark("other"), { group = "g" })
remuda.on("r", mark("v2"), { group = "g", id = "x" })
remuda.on("r", mark("same-id-other-group"), { group = "h", id = "x" })
remuda.emit("r")
assert(table.concat(ran, ",") == "other,v2,same-id-other-group", table.concat(ran, ","))
assert(not pcall(remuda.on, "r", mark("bad"), { depth = "high" }), "a non-number depth is refused")
