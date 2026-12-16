std = "lua54"
max_line_length = false
-- Colon methods sometimes close over a native handle instead of using self.
self = false

files["remuda-node/src"] = { max_cyclomatic_complexity = 7 }
files["remuda-browser/gui"] = { max_cyclomatic_complexity = 7 }

files["remuda-node/src/tools.lua"] = { globals = {"remuda"} }
files["remuda-node/src/script/execution_guards.lua"] = {
  globals = {"pcall", "xpcall", "coroutine.create", "coroutine.resume", "coroutine.wrap"},
  read_globals = {"__remuda_budget_expired", "__remuda_install_coroutine_hook", "__remuda_charge_coroutine"},
}
files["remuda-node/src/workspace/controllers"] = { read_globals = {"event", "state", "resume", "wide"} }
files["remuda-browser/gui/resume-reply.lua"] = { read_globals = {"event", "state"} }
files["remuda-node/tests"] = { globals = {"remuda"} }
files["remuda-node/tests/fixtures/layout_fields.lua"] = { read_globals = {"event"} }
files["remuda-node/tests/fixtures/deferred.lua"] = { read_globals = {"event", "state"} }
files["remuda-node/tests/fixtures/cli_parse"] = { globals = {"dump", "spec"} }
files["remuda-node/tests/fixtures/db"] = { read_globals = {"open", "victim"} }
files["remuda-node/tests/fixtures/presentation_policy"] = {
  globals = {"transitions"},
  read_globals = {"move", "state", "event", "confirmed", "ready", "panes"},
}
files["remuda-node/tests/fixtures/schedule/each_due_schedule_gets_a_fresh_instruction_budget.lua"] = { globals = {"total"} }
-- Keep the historical compatibility script byte-for-byte intact.
files["remuda-node/tests/api/v5.lua"] = { ignore = {"411/bad_timeout", "411/file_error"} }
files["remuda-node/tests/fixtures/mod_lifecycle/weak_start.lua"] = { globals = {"captures"}, read_globals = {"generation"} }
