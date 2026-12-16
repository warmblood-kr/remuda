remuda._butler_paired_inbox = function(request, mailbox_id)
    assert(remuda.caller().kind == "paired_inbox")
    assert(request.kind == "list" and request.session == "butler")
    assert(request.instance_id == "exact-instance")
    assert(mailbox_id == "01ARZ3NDEKTSV4RRFFQ69G5FAV")
    if request.after_seq == 8 then return { body = string.rep("x", 70 * 1024) } end
    assert(request.after_seq == 7)
    return { thread_id = "authorized-home-only" }
end
