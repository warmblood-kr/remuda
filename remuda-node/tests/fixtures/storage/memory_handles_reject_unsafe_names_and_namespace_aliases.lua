local s = remuda.storage
for _, namespace in ipairs({"", ".", "..", "a/b", "a\\b"}) do
    assert(not pcall(function() s.get(namespace) end))
end
local files = s.get("safe"):data()
for _, name in ipairs({"colon:name", "star*name", "question?name", "less<name", "greater>name", "pipe|name", 'quote"name', "trail.", "trail ", "CON", "prn", "AUX.txt", "nul.txt", "COM1", "com9.log", "LPT1", "lpt9.log"}) do
    assert(not pcall(function() files:write(name, "x") end), name)
end
