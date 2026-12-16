for _, row in ipairs(remuda.session.list()) do
  if row.name == "status" then
    assert(type(row.program_status) == "table", "status must be present")
    assert(row.program_status.state == "working", "state is typed")
    assert(row.program_status.app == "codex", "app is bounded metadata")
    assert(row.program_status.title == "Review OSC task", "title is bounded display text")
    assert(row.program_status.msg == nil, "message text is never exposed")
    assert(type(row.program_status_age) == "number", "age is monotonic")
    return
  end
end
error("status session was not listed")
