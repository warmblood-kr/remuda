local text
remuda.session = {list=function() return {{name='',alive=true},{name='other',alive=true}} end}
remuda.buffer = {new=function() return {set=function(_,value) text=value end} end}
remuda._refresh_sessions_buffer(80, 0, '')
assert(text:find('other', 1, true), text)
assert(text:find('\27[1;7;36m\27[0m', 1, true), text)
assert(not pcall(remuda._render_sessions_snapshot, {{name='',instance_id='i'}}, 30))
