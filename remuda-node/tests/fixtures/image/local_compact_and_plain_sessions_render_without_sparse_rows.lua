local contents = 'unchanged'
remuda.session = {list = function() return {
    {name='agent-one', instance_id='1', alive=true},
    {name='shell', instance_id='2', alive=true},
    {name='agent-two', instance_id='3', alive=true},
} end}
remuda.buffer = {new = function(name)
    assert(name == '*sessions*')
    return {set = function(_, value) contents = value end}
end}
remuda.session_list_decorate = function(row)
    if row.name ~= 'shell' then return {layout='compact', description='codex'} end
end
remuda._refresh_sessions_buffer(80, 0, 'agent-one')
assert(contents:sub(1, 2) == '\30' .. '1')
local _, line_count = contents:gsub('\n', '')
assert(line_count == 3, contents)
assert(contents:find('agent%-one') and contents:find('shell') and contents:find('agent%-two'))
