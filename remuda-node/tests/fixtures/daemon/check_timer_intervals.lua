local marks = remuda._timer_marks
assert(remuda._timer_after_error, "a callback error stopped later timers")
assert(#marks >= 3,
  "interval did not continue: " .. #marks .. " [" .. table.concat(marks, ",") .. "]")
for index = 2, #marks do
  assert(marks[index] - marks[index - 1] >= 15,
    "interval burst-fired: " .. table.concat(marks, ","))
end
return #marks
