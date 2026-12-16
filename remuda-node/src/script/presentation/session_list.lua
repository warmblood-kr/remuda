local remuda, register, nonempty, positive_integer = ...

-- The left session list, re-expressed as the "*sessions*" buffer instead of
-- being drawn straight out of Rust.
--
-- `tui.rs` keeps the cursor mark only: which row is selected is a per-viewer
-- fact, not buffer content.  Everything else people see in the session list
-- — status color, detail, and the breathing room between sessions — belongs
-- here, where a live Lua image can revise it without rebuilding the TUI.
--
-- A render result carries the exact identity alongside every block. The
-- caller provides one snapshot; this function does not query the registry or
-- write the shared *sessions* buffer. Extensions receive copies, so changing
-- a row cannot redirect the identity bound to its rendered block.
local function session_copy(session)
  local copies, count = {}, 0
  local function copy(value, depth)
    if type(value) ~= "table" then return value end
    if copies[value] then return copies[value] end
    assert(depth <= 16, "session data too deep")
    local out = {}
    copies[value] = out
    for key, item in pairs(value) do
      count = count + 1
      assert(count <= 8192, "session data too large")
      out[copy(key, depth + 1)] = copy(item, depth + 1)
    end
    return out
  end
  return copy(session, 0)
end

-- The status cell in front of every name: two terminal cells, then a
-- separator. The horse means a working program; a hollow circle a fresh idle
-- one; "!" a program waiting for a human. Everything else keeps the filled dot,
-- green while alive and red when dead — liveness outranks advisory state, and
-- the dot's colour is the only place the list says it. A decorator that still
-- reports an activity keeps its meaning as an icon; its word is not drawn.
local status_icons = {
  working = "🏇",
  idle = "\27[32m○\27[0m ",
  blocked = "\27[31m!\27[0m ",
}
local activity_state = {working = "working", idle = "idle", ["needs you"] = "blocked", other = "other"}

local function status_cell(session, decoration)
  if not session.alive then return "\27[31m●\27[0m " end
  local status = session.program_status
  local fresh = session.program_status_fresh == true and type(status) == "table"
  local activity = decoration.activity
  return (fresh and status_icons[status.state])
    or status_icons[activity_state[activity]]
    or "\27[32m●\27[0m "
end

local function validate_snapshot_size(sessions)
  local count, length = 0, #sessions
  assert(length <= 256, "session snapshot too large")
  for key in pairs(sessions) do
    assert(positive_integer(key, length), "invalid session snapshot key")
    count = count + 1
  end
  assert(count == length, "sparse session snapshot")
end

local function valid_snapshot_key(value)
  return nonempty(value) and #value <= 256 and not value:find("[%z\1-\31\127]")
end

local function snapshot_entries(sessions, strict)
  assert(type(sessions) == "table", "invalid session snapshot")
  if strict then validate_snapshot_size(sessions) end
  local ordered, seen, frameable = {}, {}, true
  for _, session in ipairs(sessions) do
    assert(type(session) == "table" and type(session.name) == "string", "invalid session name")
    if strict then
      assert(valid_snapshot_key(session.name), "invalid session name")
    elseif session.name:find("[\t\r\n]") then
      frameable = false
    end
    assert(not seen[session.name], "duplicate session name")
    local id = session.instance_id
    if strict then assert(valid_snapshot_key(id), "unbound session instance") end
    seen[session.name] = { name = session.name, instance_id = id, snapshot = session_copy(session), depth = 0 }
    ordered[#ordered + 1] = seen[session.name]
  end
  return ordered, seen, frameable
end

local function session_depth(value)
  local depth = tonumber(value)
  if not depth or depth ~= depth then return 0 end
  return math.max(0, math.min(20, math.floor(depth)))
end

local function ordered_entries(requested, ordered, remaining)
  -- Consume each known name once, then append omitted sessions in source order.
  local result = {}
  for _, item in ipairs(requested) do
    local entry = type(item) == "table" and remaining[item.name]
    if entry then
      entry.depth = session_depth(item.depth)
      result[#result + 1], remaining[entry.name] = entry, nil
    end
  end
  for _, entry in ipairs(ordered) do
    if remaining[entry.name] then result[#result + 1] = entry end
  end
  return result
end

local function session_order(ordered, seen, frameable)
  if frameable and type(remuda.session_order) == "function" then
    local copies = {}
    for _, entry in ipairs(ordered) do copies[#copies + 1] = session_copy(entry.snapshot) end
    local ok, requested = pcall(remuda.session_order, copies)
    if ok and type(requested) == "table" then
      return ordered_entries(requested, ordered, seen), true
    end
  end
  return ordered, false
end

local function safe_text(value, limit)
  if not nonempty(value) then return nil end
  value = value:gsub("[%z\1-\31\127]", " ")
  if not utf8.len(value) then return nil end
  if #value <= limit then return value end
  -- Byte limits must never split a code point.
  return value:sub(1, utf8.offset(value, 0, limit + 1) - 1)
end

local function session_hint(hook, entry)
  if type(hook) ~= "function" then return nil end
  local ok, value = pcall(hook, session_copy(entry.snapshot))
  if ok then return value end
end

local function session_detail(entry, decoration)
  local fields = {safe_text(decoration.agent_kind, 32)}
  fields[#fields + 1] = safe_text(decoration.description, 160)
  if #fields > 0 then return table.concat(fields, " · ") end
  -- Activity alone suppresses legacy detail, even when it has no icon.
  if not activity_state[decoration.activity] then
    return safe_text(session_hint(remuda.session_detail, entry), 256)
  end
end

local function decorate_session(entry)
  local decoration = session_hint(remuda.session_list_decorate, entry)
  if type(decoration) ~= "table" then decoration = {} end
  entry.detail = session_detail(entry, decoration)
  entry.status = status_cell(entry.snapshot, decoration)
  return decoration.layout == "compact"
end

local function selected_session(entry, index, selected_name, selected_id, selected_index)
  if selected_name == nil then return index - 1 == selected_index end
  return entry.name == selected_name and (selected_id == nil or entry.instance_id == selected_id)
end

local name_styles = {[true] = "\27[1;7;36m", [false] = "\27[1m"}
local function session_lines(entry, selected, compact)
  local pad = string.rep(" ", 2 * entry.depth)
  local style = name_styles[selected]
  local first = pad .. entry.status .. " " .. style .. entry.name .. "\27[0m"
  local second = ""
  if entry.detail then
    second = "\27[2m" .. entry.detail .. "\27[0m"
    if compact then return { first .. "  " .. second } end
  end
  if compact then return { first } end
  return { first, pad .. second, pad }
end

local function render_session_snapshot(sessions, _, selected_name, selected_id, strict, selected_index)
  local entries, seen, frameable = snapshot_entries(sessions, strict)
  local ordered, has_order = session_order(entries, seen, frameable)
  local height = 3
  for _, entry in ipairs(ordered) do
    if decorate_session(entry) then height = 1 end
  end
  local rows = {}
  for index, entry in ipairs(ordered) do
    local selected = selected_session(entry, index, selected_name, selected_id, selected_index)
    rows[index] = {
      name = entry.name, instance_id = entry.instance_id,
      lines = session_lines(entry, selected, height == 1),
    }
  end
  return { height = height, entries = rows, has_order = has_order }
end

function remuda._render_sessions_snapshot(sessions, width, selected_name, selected_id)
  return render_session_snapshot(sessions, width, selected_name, selected_id, true)
end

-- The local pane retains its existing buffer contract, but delegates layout
-- to the same snapshot renderer that a future remote view can use.
function remuda._refresh_sessions_buffer(width, selected, selected_name)
  local sessions = remuda.session.list()
  local view = render_session_snapshot(sessions, width, selected_name, nil, false, selected or 0)
  local lines, names = { "\30" .. tostring(view.height) }, {}
  for _, entry in ipairs(view.entries) do names[#names + 1] = entry.name end
  if #view.entries == 0 then
    lines[#lines + 1] = "the herd is empty."
    lines[#lines + 1] = "press n to start a session."
  else
    if view.has_order then lines[#lines + 1] = "\31" .. table.concat(names, "\t") end
    for _, entry in ipairs(view.entries) do for _, line in ipairs(entry.lines) do lines[#lines + 1] = line end end
  end
  remuda.buffer.new("*sessions*"):set(table.concat(lines, "\n"))
end
register("_refresh_sessions_buffer", "Rebuild the *sessions* buffer's content.", "_refresh_sessions_buffer(width, selected) -> nil")
register("_render_sessions_snapshot", "Render the bounded session-list rows used by the local client pane; display only.", "_render_sessions_snapshot(sessions, width, selected_name, selected_id) -> rows")
