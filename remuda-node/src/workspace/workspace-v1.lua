-- remuda-workspace:1
-- Host bindings validate the selected session, message, and Drive grant.
if event.kind == "notification.open" then
    return "notification.review"
end
if event.kind == "review.begin" and event.wide then
    return "review.read"
end
if event.kind == "review.closed" or event.kind == "review.failed" then
    return "review.restore_origin"
end
if event.kind == "review.ready" then
    return "review.focus_document"
end
-- Preserve native session preferences, explicit keys, and sidebar focus.
return "default"
