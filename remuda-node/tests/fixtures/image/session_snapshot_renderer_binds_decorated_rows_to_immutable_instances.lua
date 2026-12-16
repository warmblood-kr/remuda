remuda.buffer = {new = function() error('shared buffer touched') end}
remuda.session_order = function(sessions)
    return {{name='child', depth=1}, {name='lead', depth=0}}
end
remuda.session_list_decorate = function(session)
    local description = session.name == 'child' and 'codex · model · 42%' or 'claude'
    session.instance_id = 'tampered'
    return { layout='compact', description=description }
end
local view = remuda._render_sessions_snapshot({
    {name='lead', instance_id='lead-1', alive=true},
    {name='child', instance_id='child-1', alive=true},
}, 50, 'child', 'child-1')
assert(view.height == 1 and #view.entries == 2)
assert(view.entries[1].name == 'child' and view.entries[1].instance_id == 'child-1')
assert(view.entries[1].lines[1]:find('codex', 1, true))
assert(view.entries[1].lines[1]:sub(1, 2) == '  ')
assert(view.entries[2].name == 'lead' and view.entries[2].instance_id == 'lead-1')
