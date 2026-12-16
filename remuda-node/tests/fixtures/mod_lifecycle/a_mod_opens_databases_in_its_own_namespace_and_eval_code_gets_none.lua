return {
  api = "remuda-module-v1", state_version = 1,
  initialize = function() return {} end,
  start = function(state)
    state.db = assert(remuda.db.open("notes"))
    assert(state.db:batch("CREATE TABLE IF NOT EXISTS n (x)"))
    assert(state.db:exec("INSERT INTO n VALUES (?)", {"from start"}))
  end,
  tools = {{ name = "sample_note_count",
    about = "Count rows in this mod's notes database.",
    run = function(state) return state.db:query("SELECT count(*) AS c FROM n")[1].c end }},
}
