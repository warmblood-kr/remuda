-- Each controller contributes defaults to this single event evaluation.
local controllers = ...
local actions = {
    ["workspace.open"] = {
        available_first = false, unread_first = false, participants_only = false,
        compact_sidebar = false, confirm_web = false,
    },
}
local transitions = {idle = {}}
local function move(next_state, command)
    return {state = next_state, command = command}
end

for i = 1, #controllers do
    controllers[i](actions, transitions, move)
end

if state then
    local phase = transitions[state]
    return phase and phase[event.kind]
end
return actions[event.kind] or "default"
