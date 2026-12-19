local view = remuda._render_sessions_snapshot({
    {name='work', instance_id='new', alive=true}
}, 40, 'work', 'old')
assert(view.entries[1].instance_id == 'new')
assert(not view.entries[1].lines[1]:find('\27[1;7;36m', 1, true))
local selected = remuda._render_sessions_snapshot({
    {name='work', instance_id='new', alive=true}
}, 40, 'work', 'new')
assert(selected.entries[1].lines[1]:find('\27[1;7;36m', 1, true))
