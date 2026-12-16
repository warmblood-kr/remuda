remuda.new("driven", {"sh"})
remuda.send("driven", "echo $((6*7))-first")

local tries = 500
local function react_to_first_answer()
  if remuda.capture("driven"):find("42%-first") then
    -- The branch is the part shell cannot do: what is sent next depends
    -- on what came back.
  remuda.send("driven", "echo $((11*11))-second")
  elseif tries == 0 then
    error("the first answer never appeared")
  else
    tries = tries - 1
    remuda.after(0.02, react_to_first_answer)
  end
end
remuda.after(0.02, react_to_first_answer)
