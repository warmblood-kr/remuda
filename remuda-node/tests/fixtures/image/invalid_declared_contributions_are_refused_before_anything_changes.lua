local function with(contributes)
  return { api = "remuda-module-v1", state_version = 1,
    initialize = function() return {} end, contributes = contributes }
end
assert(remuda._activate_module("guest", with({ p = {{ id = "kept" }} })))
for _, bad in ipairs({ { p = {{ id = "a" }, { id = "a" }} }, { p = {{}} },
                       { p = { "x" } }, { [""] = {{ id = "a" }} }, "x" }) do
  assert(not pcall(remuda._activate_module, "guest", with(bad)))
  local list = remuda.contributions("p")
  assert(#list == 1 and list[1].id == "kept", "a refused declaration changed nothing")
end
