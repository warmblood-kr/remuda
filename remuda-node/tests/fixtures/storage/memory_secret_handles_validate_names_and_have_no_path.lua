local storage = remuda.storage; storage.set_default("memory")
local secret = storage.default():secret()
assert(secret:put("matrix_token", "bytes") == true); local value, err = secret:get("matrix_token"); assert(value == "bytes" and err == nil)
local other, reason = storage.get("other"):secret():get("matrix_token"); assert(other == nil and reason == "not_found")
assert(secret:delete("matrix_token") == true); assert(storage.backend() == "memory" and storage.path("secret", "matrix_token") == nil)
for _, name in ipairs({"../escape", "a/../b", "/absolute", "C:/drive", string.rep("x", 256)}) do
    assert(not pcall(function() secret:put(name, "x") end), name)
end
assert(not pcall(function() secret:put("too_large", string.rep("x", 2049)) end))
