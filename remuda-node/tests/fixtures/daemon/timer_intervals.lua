remuda._timer_marks = {}
local handle
handle = remuda.every(0.02, function()
  local marks = remuda._timer_marks
  marks[#marks + 1] = remuda.clock()
  if #marks == 1 then
    local until_time = os.clock() + 0.06
    while os.clock() < until_time do end
  end
  if #marks == 5 then handle:cancel() end
end)
remuda.after(0.01, function() error("expected timer callback failure") end)
remuda.after(0.02, function() remuda._timer_after_error = true end)
return "scheduled"
