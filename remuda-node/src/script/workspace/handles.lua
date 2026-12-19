local remuda, register, nonempty, sorted_keys = ...

-- buffer and window: named text an extension can create and show, and a
-- screen rectangle to show it in — Emacs's own split. Pure Lua state, the
-- same shape as `remuda.tools`/`remuda.schedules`: it does not survive
-- a daemon restart, and that is not a gap to close — a buffer's whole life
-- is the daemon's (see the module doc; nothing here reaches for `Registry`).
-- remuda.buffer knows nothing about what its text MEANS — `Session`'s
-- alive/attached facts, if a buffer's content is built from them, are
-- read by the caller and handed over as plain text, never by this table.

remuda.buffers = {}
register("buffers", "The `remuda.buffer` registry table, keyed by buffer name.", "table")

-- Deprecated flat spellings keep resolving dynamically through this table.
-- That matters for API v1-v4 callers which wrap/replace a flat function path:
-- namespace words still pass through the old slot during the compatibility
-- window. The alias itself calls the captured primitive, avoiding a cycle.
local deprecated_notices = {}
local through_namespace = {}
local function call_flat(name, ...)
  local prior = through_namespace[name]
  through_namespace[name] = true
  local result = table.pack(pcall(remuda[name], ...))
  through_namespace[name] = prior
  if not result[1] then error(result[2], 0) end
  return table.unpack(result, 2, result.n)
end

local function deprecated_alias(name, replacement, primitive)
  return function(...)
    if not through_namespace[name]
      and os.getenv("REMUDA_SUPPRESS_DEPRECATIONS") ~= "1"
      and not deprecated_notices[name] then
      deprecated_notices[name] = true
      io.stderr:write("deprecated: remuda." .. name .. "; use remuda.session." .. replacement .. "\n")
    end
    return primitive(...)
  end
end

local flat_session_words = {
  ls = remuda.ls,
  new = remuda.new,
  close = remuda.close,
  attach = remuda.attach,
}

local Buffer = {}
Buffer.__index = Buffer

remuda.buffer = {}
register("buffer", "Namespace for creating and listing named text buffers.", "table")

-- Create-if-absent, return-if-present — so two mods naming the same
-- buffer share it rather than racing to overwrite it.
function remuda.buffer.new(name)
  if not nonempty(name) then
    error("a buffer needs a name", 2)
  end
  local existing = remuda.buffers[name]
  if existing then
    return existing
  end
  local b = setmetatable({ name = name, text = "" }, Buffer)
  remuda.buffers[name] = b
  return b
end

function remuda.buffer.list()
  return sorted_keys(remuda.buffers)
end

-- The free-function spelling of `buffer.new(name):set(text)`, for a caller
-- that has a name but never needed the handle itself.
function remuda.buffer.set(name, text)
  remuda.buffer.new(name):set(text)
end

function Buffer:set(text)
  self.text = tostring(text)
end

function Buffer:append(line)
  self.text = self.text .. tostring(line)
end

function Buffer:get()
  return self.text
end

-- session ≠ buffer: a session is a live process this daemon runs, a buffer
-- is Lua-owned text. `session.buffer` is the buffer named after the session
-- (create-if-absent, same as `buffer.new`) — a convenience, never the session
-- itself, so nothing here duplicates what `remuda.session.list()` reports.
local Session = {}
Session.__index = function(self, key)
  if key == "buffer" then
    return remuda.buffer.new(self.name)
  elseif key == "is_busy" then
    for _, row in ipairs(remuda.session.list()) do
      if row.name == self.name then
        -- No output for a couple of seconds is a useful working/idle heuristic.
        -- `row.idle` remains since-input for callers that use that measure.
        return row.output_idle < 2.0
      end
    end
    return nil
  end
  return rawget(Session, key)
end

-- A handle onto an existing session, by name. `is_busy`/`context_left` live
-- HERE, never on `remuda.buffer` — a buffer is inert text and has no notion
-- of busy or of a context budget, whichever session's content it happens to
-- hold. (`context_left` is not implemented: a generic pty has no channel a
-- caller's token budget would arrive on. Named so a future one lands here.)
local function session_handle(name)
  if not nonempty(name) then
    error("a session needs a name", 2)
  end
  return setmetatable({ name = name }, Session)
end

remuda.session = {
  list = function(...) return call_flat("ls", ...) end,
  new = function(...) return call_flat("new", ...) end,
  close = function(...) return call_flat("close", ...) end,
  attach = function(...) return call_flat("attach", ...) end,
  resize = function(...) return remuda._session_resize(...) end,
  remote_input = function(...) return remuda._session_remote_input(...) end,
  team = function(...) return remuda._session_team(...) end,
}
setmetatable(remuda.session, {
  __call = function(_, name) return session_handle(name) end,
})
register("session", "Calling remuda.session(name) returns a handle onto that named session; the namespace also provides list, new, close, attach, resize, remote_input and team.",
  "session(name) -> handle; table {list, new, close, attach, resize, remote_input, team}")
register("session.list", "List every session in the registry, reaping exited ones unless REMUDA_KEEP_EXITED is set.", "session.list() -> {session...}")
register("session.new", "Start a session and return its name and registered instance_id. remote_input_disabled is accepted for compatibility, but current builds do not enforce the per-session opt-out (see docs/cluster-security.md).",
  "session.new(name?, argv?, cwd?, env?, options?) -> name, instance_id")
register("session.close", "End a session, live or already self-exited.", "session.close(name) -> nil")
register("session.attach", "Enter raw mode on a session.", "session.attach(name) -> nil")
register("session.resize", "Resize a session's terminal (cols 20..1000, rows 24..500).", "session.resize(name, cols, rows) -> true | nil, err")
register("session.team", "Set optional advisory team metadata (agent_kind, model, leader, remote_leader, depth) for one exact live instance. A remote_leader supplies node_fingerprint, name and instance_id. Invalid metadata is refused as a whole and never grants authority.", "session.team(name, instance_id, team | nil) -> true | nil, err")

remuda.ls = deprecated_alias("ls", "list", flat_session_words.ls)
remuda.new = deprecated_alias("new", "new", flat_session_words.new)
remuda.close = deprecated_alias("close", "close", flat_session_words.close)
remuda.attach = deprecated_alias("attach", "attach", flat_session_words.attach)
register("ls", "Deprecated alias for `remuda.session.list`.", "ls() -> {session...}")
register("new", "Deprecated alias for `remuda.session.new`; returns name and registered instance_id.", "new(name?, argv?, cwd?, env?, options?) -> name, instance_id")
register("close", "Deprecated alias for `remuda.session.close`.", "close(name) -> nil")
register("attach", "Deprecated alias for `remuda.session.attach`.", "attach(name) -> nil")

-- window: a screen rectangle showing exactly one buffer or attached session,
-- owning the lifetime of neither — closing one kills nothing it showed
-- (`docs/steps/006-lifetime.md`'s tmux rejection stays in force; only the naming
-- that shell "windows" own a session's life is what changed). No layout tree
-- yet — `split` makes a second, independent window, not a nested pane; a
-- tree is a later question if one ever actually shows up.

remuda.windows = {}
register("windows", "The `remuda.window` registry table, keyed by window id.", "table")
local next_window_id = 0

local Window = {}
Window.__index = Window

remuda.window = {}
register("window", "Namespace for the current screen window.", "table")

-- The one window that exists before anything ever splits: today's whole
-- screen, in the vocabulary this module adds. Nothing renders through it
-- yet (`remuda/src/tui.rs` still owns the real screen) — it exists so a
-- script can hold a handle without special-casing "there's no window yet".
function remuda.window.current()
  local w = remuda.windows["main"]
  if not w then
    w = setmetatable({ id = "main", shows = nil }, Window)
    remuda.windows["main"] = w
  end
  return w
end

-- SIDE is "right" or "below", per the design's own minimal surface — kept as
-- given rather than validated against a fixed list, since nothing downstream
-- interprets it yet (no real geometry exists until a later round wires this
-- into the terminal).
function Window:split(side)
  next_window_id = next_window_id + 1
  local w = setmetatable({ id = "w" .. next_window_id, shows = nil, side = side }, Window)
  remuda.windows[w.id] = w
  return w
end

-- TARGET is a buffer (from `remuda.buffer.new`) or a session name string —
-- this window's business is only "what is showing here", never the target's
-- lifetime.
function Window:show(target)
  self.shows = target
end

function Window:close()
  remuda.windows[self.id] = nil
end

-- What `window_shown_session` (tui.rs) calls instead of poking `.shows`
-- directly: leaves an explicitly shown buffer alone unless SELECTION_CHANGED
-- says the user just moved the selection — a bare tick must never reclaim
-- the window. Wire-internal like `_refresh_sessions_buffer`, not a script's
-- tool, but still registered below: every name on `remuda` is, so the
-- surface test (`the_bound_surface_is_exactly_the_protocols`) stays exact.
function remuda._sync_window_shown(name, selection_changed)
  local w = remuda.window.current()
  if getmetatable(w.shows) == Buffer and not selection_changed then
    return "buffer:" .. w.shows.name
  end
  w.shows = name
  if name == nil then
    return "nil"
  end
  return "session:" .. name
end
register(
  "_sync_window_shown",
  "Reconcile the current window with the session Rust wants to auto-follow.",
  "_sync_window_shown(name, selection_changed) -> string"
)
