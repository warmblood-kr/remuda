local config = assert(remuda._butler_inline_mail_config)
local agent = assert(config.bus.agents.butler)
local presentations, notices = {}, {}
config.receiver = {
  offer = function(alias, target, id, render, reserve)
    if alias ~= agent.alias or target ~= agent then return 'definitely_not_written' end
    local text, mode = render(2048)
    assert(reserve(text, mode), 'inline presentation requires a durable reservation')
    local row = assert(config.mail.operator_message(agent.id,id))
    local history = presentations[id] or remuda.json.array({})
    history[#history+1] = {text=text, unread=row.is_read==0, instance=agent.instance_id}
    presentations[id] = history
    return 'presented', mode
  end,
}
local notify = remuda._butler_notify
remuda._butler_notify = function(alias, text, id, ...)
  if alias == agent.alias and id then notices[id] = (notices[id] or 0) + 1 end
  return notify(alias, text, id, ...)
end
remuda._test_inline_snapshot = function(id)
  local row = config.mail.operator_message(agent.id,id)
  return remuda.json.encode({shown=presentations[id], notices=notices[id] or 0,
    read=row and row.is_read==1 or false})
end
