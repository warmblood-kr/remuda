return {
  api = "remuda-module-v1", state_version = 1,
  initialize = function() return {} end,
  start = function(state)
    state.db = assert(remuda.db.open("notes", { migrations = true }))
    assert(state.db:exec("INSERT INTO n (x) VALUES (?)", {"from start"}))
  end,
  tools = {{ name = "sample_schema",
    about = "Report the notes database's version and a row.",
    run = function(state)
      local v = state.db:query("PRAGMA user_version")[1].user_version
      local row = state.db:query("SELECT x, seen FROM n")[1]
      return v .. " " .. row.x .. " " .. row.seen
    end }},
}
