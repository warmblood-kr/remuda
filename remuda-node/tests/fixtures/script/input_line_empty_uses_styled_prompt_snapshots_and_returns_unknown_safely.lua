local original_capture = remuda.capture_styled
local current
remuda.capture_styled = function(name)
  assert(name == "fixture")
  if current == "capture-error" then error("capture failed") end
  return current
end
local function span(text, dim) return { text = text, dim = dim or false } end
local function row(...)
  local spans = {}
  for _, text in ipairs({...}) do spans[#spans + 1] = type(text) == "table" and text or span(text) end
  return spans
end
local function screen(rows, cursor_row)
  cursor_row = cursor_row or 1
  local parts = {}
  for _, part in ipairs(rows[cursor_row] or {}) do parts[#parts + 1] = part.text or "" end
  local raw = table.concat(parts):gsub("\194\160", " ")
  local col = raw:sub(1, 3) == "│" and 5 or 3
  return { rows = rows, cursor = { row = cursor_row, col = col, visible = true } }
end
local function answer(opts)
  return remuda.input_line_empty("fixture", opts)
end
local function both(snapshot, kind, expected)
  current = snapshot
  local generic, generic_reason = answer()
  assert(generic == expected, "generic result: " .. tostring(generic) .. " / " .. tostring(generic_reason))
  local specific, specific_reason = answer({ kind = kind })
  assert(specific == expected, kind .. " result: " .. tostring(specific) .. " / " .. tostring(specific_reason))
end

-- Empty prompt forms for each kind are checked both with an explicit
-- kind and through the generic parser on the exact same snapshot.
both(screen({ row("❯ ") }), "shell", true)
both(screen({ row("│ ❯ │") }), "claude", true) -- U+00A0 is Claude's empty prompt.
both(screen({ row("> ") }), "codex", true)

both(screen({ row("❯ typed command") }), "shell", nil)
both(screen({ row("│ ❯ draft│"), row("│ continuation│"), row("╰ footer") }), "claude", nil)
both(screen({ row("> draft"), row("3.2k tokens · context left") }), "codex", nil)

current = screen({ row("❯ ", span("suggested text", true)) })
assert(answer({ kind = "shell" }) == true)

-- The visible Codex empty placeholder is recognized without opts.kind
-- for any caller; explicit non-Codex policy retains Butler's behavior.
current = screen({ row("> Ask Codex to do anything") })
assert(answer() == true)
assert(answer({ kind = "codex" }) == true)
assert(answer({ kind = "shell" }) == nil)

-- Codex status/trace rows below the cursor are footer area. A visible
-- paste placeholder in the cursor composer is still content.
both(screen({ row("> "), row("3.2k tokens · context left") }), "codex", true)
current = screen({ row("> my draft · notes") })
local footer_draft, footer_reason = answer({ kind = "codex" })
assert(footer_draft == nil and footer_reason:find("visible text", 1, true))
current = screen({ row("> "), row("gpt 5 · 40%") })
-- known limit, see docs: rows below the cursor do not affect the result.
assert(answer() == true)
assert(answer({ kind = "codex" }) == true)
assert(answer({ kind = "shell" }) == true)
current = screen({ row("❯ "), row("? for shortcuts") })
assert(answer({ kind = "shell" }) == true)
assert(answer({ kind = "claude" }) == true)
both(screen({ row("> "), row("2026-10-03T12:00:00Z INFO codex: startup trace") }), "codex", true)
both(screen({ row("❯ [Pasted text #1 +5 lines]") }), "shell", nil)

current = screen({ row("ordinary terminal output") })
local unknown, reason = answer()
assert(unknown == nil and type(reason) == "string" and reason:find("prompt glyph", 1, true))

current = screen({ row("❯ ") })
current.cursor.visible = false
unknown, reason = answer()
assert(unknown == nil and type(reason) == "string" and reason:find("hidden", 1, true))

current = screen({ row("❯ ") })
unknown, reason = answer({ kind = "gemini" })
assert(unknown == nil and type(reason) == "string" and reason:find("opts.kind", 1, true))

current = screen({ row("❯ ") })
current.cursor.row = 2
unknown, reason = answer()
assert(unknown == nil and type(reason) == "string" and reason:find("outside", 1, true))

current = "capture-error"
unknown, reason = answer()
assert(unknown == nil and type(reason) == "string" and reason:find("capture failed", 1, true))

remuda.capture_styled = original_capture
unknown, reason = remuda.input_line_empty("missing-session")
assert(unknown == nil and type(reason) == "string" and reason:find("no such session", 1, true))

local word = remuda._registry.input_line_empty
assert(word and word.signature == "input_line_empty(session, opts?) -> true | nil, reason")
assert(word.about:find("opts.kind", 1, true) and word.about:find("contiguous composer block", 1, true))
assert(word.about:find("true means only that the cursor row matches the empty-prompt shape; callers must add per-kind checks", 1, true))
assert(word.about:find("'? for shortcuts' for every kind", 1, true))
assert(word.about:find("Unlike Butler's helper", 1, true))
assert(word.about:find("continuation prompt after a blank row", 1, true))
assert(word.about:find("rows below the cursor are not inspected", 1, true))
