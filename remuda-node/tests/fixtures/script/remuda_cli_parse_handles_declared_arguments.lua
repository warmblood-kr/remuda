local spec = {
  name = "remuda butler matrix",
  options = {
    { long = "room", value = "ROOM", help = "Room ID", global = true },
    { long = "json", help = "Print JSON", global = true },
  },
  verbs = {
    thread = {
      about = "Show every reply in a Matrix thread",
      args = { { name = "EVENT_ID", help = "Event that starts the thread" } },
      next = "remuda butler matrix reply EVENT_ID TEXT",
    },
  },
}
local result = remuda.cli.parse(spec, { "--room", "!r", "thread", "$abc", "--json" })
assert(result.ok == true, "expected parse success")
assert(result.verb == "thread", "expected selected verb")
assert(result.values.room == "!r", "expected room option")
assert(result.values.EVENT_ID == "$abc", "expected positional value")
assert(result.values.json == true, "expected boolean option")

local help = remuda.cli.parse(spec, { "thread", "--help" })
assert(help.ok == false and help.kind == "help" and help.code == 0, "expected help result")
assert(help.text:find("Usage:", 1, true), "help should include Usage")
assert(help.text:find("Next: remuda butler matrix reply EVENT_ID TEXT", 1, true), "help should include Next")

local error = remuda.cli.parse(spec, { "thread", "--jsno", "x" })
assert(error.ok == false and error.kind == "error" and error.code == 2, "expected error result")
assert(error.text:find("Did you mean '--json'", 1, true), "error should suggest --json")
