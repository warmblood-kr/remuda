local name, instance = remuda.session.new("team-lua", {})
assert(name == "team-lua", "session.new name")
assert(type(instance) == "string" and #instance > 0, "session.new instance")
assert(remuda.session.team(name, instance, {
  agent_kind = "codex",
  model = "gpt-6.1",
  leader = { name = name, instance_id = instance },
  depth = 1,
}))

local function row_named(wanted)
  for _, item in ipairs(remuda.session.list()) do
    if item.name == wanted then return item end
  end
end
local row = row_named(name)
assert(row and row.team, "team missing from session.list")
assert(row.team.agent_kind == "codex")
assert(row.team.model == "gpt-6.1")
assert(row.team.leader.name == name and row.team.leader.instance_id == instance)
assert(row.team.depth == 1)

local ok, err = remuda.session.team(name, "stale-instance", { model = "x" })
assert(ok == nil and type(err) == "string", "stale instance must be refused")
local ok2, err2 = remuda.session.team(name, instance, { depth = 21 })
assert(ok2 == nil and type(err2) == "string", "depth 21 must be refused")

assert(remuda.session.team(name, instance, {
  model = "gpt-6.2",
  leader = { name = "ghost", instance_id = "ghost" },
  depth = 2,
}))
row = row_named(name)
assert(row.team.model == "gpt-6.2")
assert(row.team.leader == nil, "stale leader must be omitted")

assert(remuda.session.team(name, instance, nil))
row = row_named(name)
assert(row.team == nil, "cleared team must be absent")
