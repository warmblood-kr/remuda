remuda.new("driven", {"sh"})
local s = remuda.session("driven")
assert(type(s.is_busy) == "boolean", "session.is_busy must be a boolean")

s.buffer:set("via session.buffer")
assert(remuda.buffer.new("driven"):get() == "via session.buffer",
  "session.buffer must be the buffer named after the session")

remuda.buffer.set("driven", "via buffer.set")
assert(s.buffer:get() == "via buffer.set",
  "buffer.set(name, text) must reach the same buffer session.buffer does")

local b = remuda.buffer.new("standalone")
assert(b.is_busy == nil, "a buffer must never carry is_busy")
assert(b.context_left == nil, "a buffer must never carry context_left")
