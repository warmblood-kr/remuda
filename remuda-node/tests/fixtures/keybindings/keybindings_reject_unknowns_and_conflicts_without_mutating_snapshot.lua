local generation = remuda.keymap_snapshot().generation
for _, spec in ipairs({
    {context='missing', key='x', action='session.toggle_list', help='list'},
    {context='session.list.browse', key='x', action='missing', help='list'},
    {context='session.list.browse', key='unknown-key', action='session.toggle_list', help='list'},
    {context='session.list.browse', key='l', action='session.toggle_list', help='duplicate'},
    {context='session.list.browse', key='q', action='session.toggle_list', help='list'},
}) do assert(not pcall(remuda.define_key, spec)) end
assert(not pcall(remuda.rebind, 'session.list.browse', 'session.toggle_list', 'q'))
assert(remuda.keymap_snapshot().generation == generation)
local function toggle() for _, r in ipairs(remuda.keymap_snapshot().rows) do if r.action == 'session.toggle_list' then return r end end end
assert(toggle().key == 'l')
