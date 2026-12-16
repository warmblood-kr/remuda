remuda.unbind('session.list.browse', 'l')
remuda.unbind('session.list.browse', 'm')
remuda.unbind('session.list.browse', 'a')
local before = remuda.keymap_snapshot().generation
for _, help in ipairs({'bad\0help', 'bad\27help', 'bad\194\128help', 'bad\194\159help'}) do
    local ok = pcall(remuda.define_key, {context='session.list.browse', key='z', action='session.toggle_list', help=help})
    assert(not ok, 'control character help must be refused')
    assert(remuda.keymap_snapshot().generation == before, 'failed declaration must not commit')
    assert(#remuda.keymap_snapshot().rows == 0)
end
remuda.define_key{context='session.list.browse', key='z', action='session.toggle_list', help='목록 …'}
assert(remuda.keymap_snapshot().rows[1].help == '목록 …')
