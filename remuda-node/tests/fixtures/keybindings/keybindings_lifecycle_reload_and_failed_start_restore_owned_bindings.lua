local function declaration(key, fail)
    return {api='remuda-module-v1', state_version=1,
        initialize=function() return {} end,
        start=function()
            remuda.rebind('session.list.browse', 'session.toggle_list', key)
            if fail then error('start failed') end
        end}
end
local function toggle() for _, r in ipairs(remuda.keymap_snapshot().rows) do if r.action == 'session.toggle_list' then return r end end end
-- Dropping this mod would uncover the default toggle on a key the user now owns.
local stops = 0
local current = declaration('z')
current.stop = function() stops = stops + 1 end
local fresh, data, begin = remuda._activate_module('guest', current)
assert(fresh)
begin(data)
remuda.rebind('session.list.browse', 'session.compose', 'l')
local before = remuda.keymap_snapshot().generation
local accepted, problem = pcall(remuda._activate_module, 'guest', current)
assert(not accepted and tostring(problem):match('conflicting binding'))
assert(stops == 0 and remuda.keymap_snapshot().generation == before)
remuda.rebind('session.list.browse', 'session.compose', 'm')
local ok, state, start = remuda._activate_module('guest', declaration('z'))
assert(ok); start(state)
assert(toggle().key == 'z')
local ok2, state2, start2, rollback = remuda._activate_module('guest', declaration('M-l', true))
assert(ok2); assert(not pcall(start2, state2)); rollback()
assert(toggle().key == 'z')
local ok3, _, _, undo = remuda._activate_module('guest', {api='remuda-module-v1', state_version=1, initialize=function() return {} end})
assert(ok3); assert(toggle().key == 'l')
undo()
assert(toggle().key == 'z')
local other_ok, other_state, other_start = remuda._activate_module('other', declaration('M-l'))
assert(other_ok); assert(not pcall(other_start, other_state))
remuda.rebind('session.list.browse', 'session.toggle_list', 'M-l')
local ok4, state4, start4 = remuda._activate_module('guest', declaration('z'))
assert(ok4); start4(state4)
assert(toggle().key == 'M-l', 'user override survives mod reload')
