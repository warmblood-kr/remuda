local spec = {
    name="remuda",
    verbs={
        go={next="remuda",args={
            {name="KIND",help="kind"},
            {name="NAME",help="name",required=false},
        }},
        body={next="remuda",args={
            {name="WORDS",help="words",multiple=true,required=false},
        }},
    },
}
local absent = remuda.cli.parse(spec, {"go", "claude"})
assert(absent.ok and absent.values.KIND == "claude" and absent.values.NAME == nil, "optional trailing positional should be absent")
local present = remuda.cli.parse(spec, {"go", "claude", "x"})
assert(present.ok and present.values.KIND == "claude" and present.values.NAME == "x", "optional trailing positional should be captured")
local missing = remuda.cli.parse(spec, {"go"})
assert(not missing.ok and missing.kind == "error" and missing.text:find("Usage: remuda go KIND [NAME]", 1, true), "required first positional should still produce a usage error")
local empty_body = remuda.cli.parse(spec, {"body"})
assert(empty_body.ok and empty_body.values.WORDS == nil, "empty optional multiple positional should parse with no value")
