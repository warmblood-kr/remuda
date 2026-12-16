local function with(id)
  return { api = "remuda-module-v1", state_version = 1,
    initialize = function() return {} end,
    contributes = { ["host.command"] = {{ id = id, label = "mine" }} } }
end
assert(remuda._activate_module("alpha", with("shared")))
local ok, err = pcall(remuda._activate_module, "beta", with("shared"))
assert(not ok, "a cross-mod replace must be refused")
err = tostring(err)
for _, part in ipairs({ "alpha", "beta", "host.command/shared" }) do
  assert(err:find(part, 1, true), "error must name " .. part .. ": " .. err)
end
local list = remuda.contributions("host.command")
assert(#list == 1 and list[1].owner == "alpha", "the owner's entry is untouched")
assert(remuda._activate_module("alpha", with("shared")), "the owner may still reload it")
local replaced, replace_error = pcall(remuda.contribute, "host.command", "shared", { label = "imperative" })
assert(not replaced and tostring(replace_error):find("alpha", 1, true),
  "an owner-less caller cannot replace a mod's contribution")
assert(remuda.contributions("host.command")[1].entry.label == "mine",
  "the owner's entry remains untouched")
