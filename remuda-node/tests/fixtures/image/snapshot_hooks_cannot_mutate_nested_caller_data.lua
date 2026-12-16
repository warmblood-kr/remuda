local source = {name='one', instance_id='i', alive=true, program_status={state='working', nested={count=2}}}
remuda.session_order = function(rows) rows[1].program_status.nested.count=9; return {} end
remuda.session_list_decorate = function(row) row.program_status.state='idle' end
remuda._render_sessions_snapshot({source}, 30)
assert(source.program_status.state == 'working')
assert(source.program_status.nested.count == 2)
