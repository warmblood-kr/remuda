assert(type(remuda.random_bytes) == "function", "remuda.random_bytes is missing")

assert(#remuda.random_bytes(1) == 1, "random_bytes accepts the lower boundary")
assert(#remuda.random_bytes(65536) == 65536, "random_bytes accepts the upper boundary")
assert(#remuda.random_bytes(32.0) == 32, "integer-valued Lua floats are accepted")
local first = remuda.random_bytes(32)
local second = remuda.random_bytes(32)
assert(type(first) == "string" and #first == 32, "random_bytes returns exactly n bytes")
assert(first ~= second, "independent random_bytes calls should differ")

for _, n in ipairs({ 0, -1, 1.5, "4", 65537, 2^53, 0/0, math.huge }) do
  local ok = pcall(remuda.random_bytes, n)
  assert(not ok, "random_bytes should reject " .. tostring(n))
end
