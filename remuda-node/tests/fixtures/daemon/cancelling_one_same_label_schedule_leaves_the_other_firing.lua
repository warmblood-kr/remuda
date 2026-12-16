remuda.fired_a, remuda.fired_b = 0, 0
remuda.handle_a = remuda.schedule({
  name = "dup",
  every = 0.01,
  run = function() remuda.fired_a = remuda.fired_a + 1 end,
})
remuda.handle_b = remuda.schedule({
  name = "dup",
  every = 0.01,
  run = function() remuda.fired_b = remuda.fired_b + 1 end,
})
