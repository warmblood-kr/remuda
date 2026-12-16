total = 0
for _ = 1, 4 do
  remuda.schedule({
    every = 1,
    run = function()
      local sum = 0
      for i = 1, 100000 do sum = sum + i end
      total = total + sum
    end,
  })
end
