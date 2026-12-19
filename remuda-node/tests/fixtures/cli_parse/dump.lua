function dump(v)
    if type(v) ~= "table" then return type(v) == "string" and '"' .. v:gsub("\n", "\\n") .. '"' or tostring(v) end
    local keys = {}
    for k in pairs(v) do keys[#keys + 1] = k end
    table.sort(keys, function(a, b) return tostring(a) < tostring(b) end)
    local out = {}
    for _, k in ipairs(keys) do out[#out + 1] = tostring(k) .. "=" .. dump(v[k]) end
    return "{" .. table.concat(out, ",") .. "}"
end
spec = {
    name="remuda",
    options={{long="json",help="j",global=true},{long="room",value="R",help="r"}},
    verbs={
        send={next="remuda send --help",args={{name="TO",help="to"},{name="BODY",help="b",multiple=true,required=false}},
            options={{long="loud",help="l"},{long="tag",value="T",help="t"}}},
    },
}
