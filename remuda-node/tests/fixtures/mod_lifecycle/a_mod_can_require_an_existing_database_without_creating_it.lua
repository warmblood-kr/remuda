return {
  api = "remuda-module-v1", state_version = 1,
  initialize = function() return {} end,
  start = function(state)
    local caps = assert(remuda.db.capabilities())
    assert(caps.must_exist == true)
    local db, why = remuda.db.open("missing", { must_exist = true })
    assert(db == nil, "must_exist opened a missing database")
    assert(why:find("refusing to create", 1, true), why)
    state.why = why
  end,
  tools = {{ name = "sample_why",
    about = "Return the must_exist refusal.",
    run = function(state) return state.why end }},
}
