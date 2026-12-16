local hook = remuda._butler_paired_inbox
local notify = remuda._butler_notify
remuda._test_paired_send_ids = {}
remuda._test_paired_notice_ids = {}
remuda._butler_paired_inbox = function(request, mailbox)
    local result = hook(request, mailbox)
    if request.kind == 'send' then table.insert(remuda._test_paired_send_ids, result.message_id) end
    return result
end
remuda._butler_notify = function(alias, text, id, ...)
    table.insert(remuda._test_paired_notice_ids, id)
    return notify(alias, text, id, ...)
end
