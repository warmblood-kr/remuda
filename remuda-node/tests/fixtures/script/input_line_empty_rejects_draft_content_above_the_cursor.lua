local current
remuda.capture_styled = function() return current end
local function row(text) return { { text = text, dim = false } } end
local function screen(rows, cursor_row)
  local raw = rows[cursor_row][1].text:gsub("\194\160", " ")
  local col = raw:sub(1, 3) == "│" and 5 or 3
  return { rows = rows, cursor = { row = cursor_row, col = col, visible = true } }
end
local function expect_unknown(snapshot, kind)
  current = snapshot
  local answer, reason = remuda.input_line_empty("fixture", { kind = kind })
  assert(answer == nil and type(reason) == "string", tostring(answer) .. " / " .. tostring(reason))
end
local function expect_empty(snapshot, kind)
  current = snapshot
  local answer, reason = remuda.input_line_empty("fixture", { kind = kind })
  assert(answer == true, tostring(answer) .. " / " .. tostring(reason))
end

local after_glyph = screen({ row("❯ ") }, 1)
after_glyph.cursor.col = 2 -- the valid position before its optional space
expect_empty(after_glyph, "shell")
local plain_col_four = screen({ row("❯ ") }, 1)
plain_col_four.cursor.col = 4
expect_unknown(plain_col_four, "shell")
local wrong_col = screen({ row("❯ ") }, 1)
wrong_col.cursor.col = 1
expect_unknown(wrong_col, "shell")

local framed_col_four = screen({ row("│ ❯ │") }, 1)
framed_col_four.cursor.col = 4
expect_empty(framed_col_four, "claude")
local framed_col_six = screen({ row("│ ❯ │") }, 1)
framed_col_six.cursor.col = 6
expect_unknown(framed_col_six, "claude")

-- Column math uses text after dim spans are discarded, so an earlier
-- dim prefix shifts the physical cursor beyond the accepted prompt columns.
local dim_prefix = { rows = {{
  { text = "ghost ", dim = true }, { text = "❯ ", dim = false }
}}, cursor = { row = 1, col = 9, visible = true } }
expect_unknown(dim_prefix, "shell")
-- Tabs are not stripped as prompt indentation; only ASCII spaces are.
expect_unknown(screen({ row("\t❯ ") }, 1), "shell")
-- A CJK glyph is not treated as whitespace before a supported prompt.
expect_unknown(screen({ row("界❯ ") }, 1), "shell")
-- NBSP is folded to one ASCII space before prompt and column checks.
local nbsp_prefix = screen({ row(" ❯ ") }, 1)
nbsp_prefix.cursor.col = 4
expect_empty(nbsp_prefix, "shell")
-- Frame recognition requires │ in the first screen column.
expect_unknown(screen({ row("  │ ❯ ") }, 1), "claude")

current = screen({ row("│ transcript"), row("╭ unrelated history"), row("❯ ") }, 3)
local generic, generic_reason = remuda.input_line_empty("fixture")
assert(generic == nil and generic_reason:find("non-blank rows", 1, true), "a stray │ must not enable Claude frame mode")

expect_empty(screen({ row("ls output"), row(""), row("❯ ") }, 3), "shell")
expect_empty(screen({
  row("history"), row(""), row("╭──────╮"), row("│ ❯  │"), row("╰──────╯"), row("? for shortcuts")
}, 4), "claude")
expect_empty(screen({ row("transcript line"), row(""), row("> Ask Codex to do anything"), row("gpt 5 · 40%") }, 3), "codex")
-- known limit, see docs: a blank row inside a composer block hides prior draft text,
-- so a later continuation prompt can still be reported as empty.
expect_empty(screen({ row("text"), row(""), row("> ") }, 3), "codex")

expect_unknown(screen({ row("❯ draft"), row("❯ ") }, 2), "shell")
expect_unknown(screen({ row("❯ draft"), row("> "), row("❯ ") }, 3), "shell")
-- A glyph-less PS1 above a PS2 row is still ambiguous.
expect_unknown(screen({ row("user@host$ node"), row("> ") }, 2), "shell")
expect_unknown(screen({ row("❯ "), row("continued draft"), row("ordinary row") }, 3), "shell")
-- In a Claude frame the first prompt row anchors the composer.
expect_unknown(screen({ row("│ ❯ draft│"), row("│ ❯ │"), row("╰ footer") }, 2), "claude")
-- Codex's placeholder does not hide text on a later composer row.
expect_unknown(screen({ row("> Ask Codex to do anything"), row("continued draft") }, 2), "codex")
