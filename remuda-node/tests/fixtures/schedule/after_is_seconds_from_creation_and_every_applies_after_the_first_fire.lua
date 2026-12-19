local fires = 0
local handle = remuda.schedule({
  every = 10,
  after = 5,
  run = function() fires = fires + 1 end,
})
remuda._run_due_schedules(100)
assert(fires == 0, "after must replace the uptime-based first deadline")
remuda._run_due_schedules(104.9)
assert(fires == 0, "schedule fired before after seconds elapsed")
remuda._run_due_schedules(105)
assert(fires == 1, "schedule did not fire at creation time plus after")
remuda._run_due_schedules(114.9)
assert(fires == 1, "every must wait after the first fire")
remuda._run_due_schedules(115)
assert(fires == 2, "every must govern subsequent firings")
remuda.cancel(handle)
