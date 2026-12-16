local remuda, register, nonempty, optional_type, positive_integer = ...

-- Input is expressed as two words: one contiguous text burst, then a
-- separately-timed submit key after the composer shows the text.
remuda.input = {}

local input_line_prompt_glyphs = { "❯", ">", "›" }
local input_placeholders = {codex = "Ask Codex to do anything"}

local function input_line_trim(text)
  local first = text:find("%S")
  if not first then return "" end
  local last = #text
  while last >= first and text:sub(last, last):match("%s") do
    last = last - 1
  end
  return text:sub(first, last)
end

local function input_line_row_text(row, ignore_dim)
  local parts = {}
  for _, span in ipairs(row or {}) do
    if not (ignore_dim and span.dim) then
      parts[#parts + 1] = span.text or ""
    end
  end
  return table.concat(parts)
end

-- Only the adjacent row matters. A blank row or the top of a Claude
-- frame separates the prompt from earlier output.
local function has_draft_above(line, framed)
  local row = line:gsub("^%s+", "")
  if framed then
    for _, border in ipairs({ "╭", "┌", "─" }) do
      if row:sub(1, #border) == border then return false end
    end
    if row:sub(1, 3) == "│" then row = row:sub(4):gsub("│%s*$", "") end
  end
  return input_line_trim(row) ~= ""
end

local function snapshot_cursor(screen)
  if type(screen) ~= "table" or type(screen.rows) ~= "table" or type(screen.cursor) ~= "table" then
    return nil, "capture_styled did not return rows and cursor metadata"
  end
  local cursor = screen.cursor
  if cursor.visible ~= true then return nil, "session cursor is hidden" end
  if not positive_integer(cursor.row, #screen.rows) then
    return nil, "session cursor row is outside the captured screen"
  end
  return cursor
end

local function parse_prompt(line, kind)
  local frame = kind == "claude"
  local offset = 0
  if (frame or kind == nil) and line:sub(1, 3) == "│" then
    line, offset = line:sub(4), 1
  end
  local spaces, body = line:match("^( *)(.*)$")
  for _, glyph in ipairs(input_line_prompt_glyphs) do
    if body:sub(1, #glyph) == glyph then
      return body:sub(#glyph + 1), offset + #spaces + 1, offset == 1 or frame
    end
  end
  -- Generic mode requires both the bar and a supported prompt glyph.
  return nil, nil, frame
end

local function prompt_empty(text, prefix, col, placeholder)
  if not text then return nil, "cursor row has no supported prompt glyph" end
  if col ~= prefix + 1 and col ~= prefix + 2 then
    return nil, "cursor column is not immediately after the prompt glyph"
  end
  text = input_line_trim(text:gsub("│%s*$", ""))
  if text == "" or text == placeholder then return true end
  return nil, "cursor prompt contains visible text"
end

-- true means only that the cursor row matches the empty-prompt shape; callers
-- must add per-kind checks. Require a visible cursor and no draft rows in its
-- contiguous composer block. Dim spans are dropped before cursor-column math,
-- and Claude frame bars must start in column one (indented frames return nil).
-- A continuation prompt after a blank row can still read as empty; rows below
-- the cursor are not checked, and the Codex placeholder is empty regardless.
local function input_line_empty_from_snapshot(kind, screen)
  local cursor, reason = snapshot_cursor(screen)
  if not cursor then return nil, reason end
  -- Only the prompt and its immediate predecessor can affect this result.
  -- Ignore dim ghost suggestions on the prompt itself.
  local line = input_line_row_text(screen.rows[cursor.row], true):gsub("\194\160", " ")
  local text, prefix, framed = parse_prompt(line, kind)
  if cursor.row > 1 then
    local above = input_line_row_text(screen.rows[cursor.row - 1], false):gsub("\194\160", " ")
    if has_draft_above(above, framed) then
      return nil, "non-blank rows appear above the cursor prompt"
    end
  end
  local placeholder = input_placeholders[kind or "codex"]
  return prompt_empty(text, prefix, cursor.col, placeholder)
end

local function valid_input_kind(kind)
  return kind == nil or kind == "shell" or kind == "claude" or kind == "codex"
end

function remuda.input_line_empty(session, opts)
  if not nonempty(session) then
    return nil, "session must be a non-empty name"
  end
  if not optional_type(opts, "table") then
    return nil, "opts must be a table"
  end
  local kind = opts and opts.kind
  if not valid_input_kind(kind) then
    return nil, "opts.kind must be shell, claude, or codex"
  end
  local ok, screen = pcall(remuda.capture_styled, session)
  if not ok then return nil, tostring(screen) end
  return input_line_empty_from_snapshot(kind, screen)
end

register(
  "input_line_empty",
  "true means only that the cursor row matches the empty-prompt shape; callers must add per-kind checks. Return true only when the cursor is immediately after a recognized prompt glyph (or one optional space) and its contiguous composer block above contains no non-blank rows; a blank row ends the block, and a Claude top frame border ends its frame. Other ambiguous screens return nil and a reason. Dim ghost spans are dropped before cursor-column math; dim ghost text is ignored, and visible paste placeholders count as content. Claude frame bars must start in column one; an indented frame returns nil. The exact Codex placeholder counts as empty for codex or generic mode. Pass opts.kind = 'shell', 'claude', or 'codex' for that policy; kind is optional, but agent-specific layouts can be ambiguous without it. Limit: a continuation prompt after a blank row inside the composer can still read as empty; rows below the cursor are not inspected (including '? for shortcuts' for every kind), and the Codex placeholder counts as empty regardless of rows below. Use stricter agent-specific recognizers in Butler Lua per kind. Unlike Butler's helper, this word requires a visible cursor, rejects unknown kinds, and recognizes only the built-in Codex placeholder.",
  "input_line_empty(session, opts?) -> true | nil, reason"
)

function remuda.input.text(session, text)
  remuda._input_text(session, tostring(text))
end

register("input", "Terminal input words for text delivery and submission.", "table")
register("input.text", "Deliver text as one burst, using bracketed paste when enabled by the child.", "input.text(session, text) -> nil")

function remuda.input.submit(session, expect)
  return remuda._input_submit(session, tostring(expect))
end

register("input.submit", "Submit visible composer text; returns 'submitted' or 'unverified'.", "input.submit(session, expect) -> status")

-- Composite: hold the session input lock across text, settle, and submission.
function remuda.type_text(session, text, settle)
  return remuda._input_type_text(session, tostring(text), settle or 0.1)
end
remuda.input.type_text = remuda.type_text
register("input.type_text", "Type text, honor the settle pause, then return 'submitted', 'unverified' or 'late'. 'late': the text is still being written to a slow pane and its Return follows when it lands (dropped after 30 s); do not resend, check the pane.", "input.type_text(session, text, settle?) -> status")
register(
  "type_text",
  "Type text into a session and submit it with Return; returns 'submitted', 'unverified' or 'late'. 'late': the text is still being written to a slow pane and its Return follows when it lands (dropped after 30 s); do not resend, check the pane.",
  "type_text(session, text, settle?) -> status"
)
