remuda.contribute("p", "b", { order = 10 })
remuda.contribute("p", "a", { order = 10 })
remuda.contribute("p", "z", { order = -5 })
remuda.contribute("p", "c", {})
remuda.contribute("other", "x", {})
local ids = {}
for i, item in ipairs(remuda.contributions("p")) do ids[i] = item.id end
assert(table.concat(ids, ",") == "z,c,a,b", table.concat(ids, ","))

remuda.contribute("p", "a", { order = -10, label = "new" })
local first = remuda.contributions("p")[1]
assert(first.id == "a" and first.entry.label == "new" and first.owner == nil)
assert(#remuda.contributions("p") == 4, "same id replaces")
assert(#remuda.contributions("none") == 0)

first.id, first.owner = "hacked", "me"
assert(remuda.contributions("p")[1].id == "a", "wrappers are copies")
for _, bad in ipairs({ { "", "i", {} }, { "p", "", {} }, { "p", "i", "x" },
                       { "p", "i", { order = "1" } } }) do
  assert(not pcall(remuda.contribute, bad[1], bad[2], bad[3]), "refused: " .. tostring(bad[2]))
end
