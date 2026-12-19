local s = remuda.storage
local a, b = s.get("first"):config(), s.get("second"):config(); local state = s.get("first"):state()
local bytes = string.char(0, 255, 1); assert(a:write("mail/a.bin", bytes) and a:exists("mail/a.bin")); local value, err = a:read("mail/a.bin"); assert(value == bytes and err == nil)
assert(b:read("mail/a.bin") == nil and state:read("mail/a.bin") == nil); local missing, reason = a:read("missing"); assert(missing == nil and reason == "not_found")
a:write("mail/b.bin", "b"); local names = a:list("mail/"); assert(#names == 2 and names[1] == "mail/a.bin" and names[2] == "mail/b.bin")
assert(a:delete("mail/a.bin") and not a:exists("mail/a.bin"))
