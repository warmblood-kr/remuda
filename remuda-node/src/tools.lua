-- The tool vocabulary: the frame is Rust, the words are Lua.
--
-- A tool is an ordinary Lua function that has been marked exported. `mcp.rs`
-- reflects this table into `tools/list` and dispatches `tools/call` back into
-- it, so a new tool costs no rebuild and no redeploy.
--
-- Written in Lua rather than Rust on purpose. Building the frame's own
-- vocabulary in the host would be doing there the job the guest was embedded to
-- do — the same argument that put the polling helper of `docs/steps/005` in Lua.
--
-- A word is callable AND carries its own description, so the next tool can be
-- written out of the last one: `remuda.tools.wait_for{session = s, pattern = p}`
-- is a normal call from any script, `-e`, or REPL line. That is what makes this
-- a vocabulary that accumulates rather than a side table of closures.

remuda.tools = {}

-- Installed mods may claim a manifest-declared shell command. The core
-- forwards its remaining words here after the mod has been explicitly
-- loaded; it never imports an extension's command parser.
remuda._extension_commands = {}

-- Owner by dynamic extent (hook-design §3): while a lifecycle mod's own code
-- runs (initialize, start, and its declared hooks, tools and schedules), what
-- it registers imperatively is tagged with its name, so reload and rollback
-- can replace it like the declared registrations.
local current_owner = nil
local keymaps = nil
if remuda._keymap_factory then
  local api
  api, keymaps = remuda._keymap_factory(function() return current_owner end,
    remuda._keymap_validate, remuda._keymap_config_status, remuda._keymap_validate_help)
  for name, fn in pairs(api) do remuda[name] = fn end
  remuda._keymap_factory, remuda._keymap_validate, remuda._keymap_config_status, remuda._keymap_validate_help = nil, nil, nil, nil
end
local module_tool_owners = {}

-- remuda.db (#778): a mod opens only databases in its own namespace. The
-- native word takes the owner explicitly; only this wrapper may supply it.
local native_db_open = remuda._db_open
remuda._db_open = nil
remuda.db = {}
function remuda.db.open(name, opts)
  local owner = current_owner
  if owner == nil then
    return nil, "no_mod: remuda.db.open works only in a mod's own code (initialize, commands, start, or its hooks, tools and schedules)"
  end
  return native_db_open(owner, name, opts)
end
function remuda.db.capabilities()
  return { must_exist = true }
end

local function with_owner(owner, fn, ...)
  local outer = current_owner
  current_owner = owner
  local result = table.pack(pcall(fn, ...))
  current_owner = outer
  if not result[1] then error(result[2], 0) end
  return table.unpack(result, 2, result.n)
end
local function timer_callback(owner, fn)
  if owner == nil then return fn end
  return function(...) return with_owner(owner, fn, ...) end
end
local native_timer_after = remuda._timer_after
local native_timer_every = remuda._timer_every
local native_timer_cancel_owner = remuda._timer_cancel_owner
remuda._timer_after = nil
remuda._timer_every = nil
remuda._timer_cancel_owner = nil
local function cancel_owner_timers(owner)
  if native_timer_cancel_owner then native_timer_cancel_owner(owner) end
end
function remuda.after(seconds, fn)
  local owner = current_owner
  return native_timer_after(seconds, timer_callback(owner, fn), owner)
end
function remuda.every(seconds, fn)
  local owner = current_owner
  return native_timer_every(seconds, timer_callback(owner, fn), owner)
end
local extension_command_owners = {}

function remuda.extension_command(name, handler)
  if type(name) ~= "string" or name == "" then error("a mod command needs a name", 2) end
  if type(handler) ~= "function" then error("a mod command needs a handler", 2) end
  remuda._extension_commands[name] = handler
  extension_command_owners[name] = current_owner
end
-- The handler's `caller.env` holds forwarded CLI environment values and must
-- not be used for authorization. Capture the native word before user Lua can
-- replace remuda.caller; its result is merged into the handler's caller data.
local native_caller = remuda.caller
local native_caller_live = remuda._caller_live
function remuda._dispatch_extension_command(name, args, caller)
  local handler = remuda._extension_commands[name]
  if not handler then
    error("mod command " .. tostring(name) .. " is not loaded; run `remuda " .. tostring(name) .. "` first", 2)
  end
  local context = native_caller()
  if context.kind == "session" then
    native_caller_live(context.session, context.instance_id)
  end
  local caller_data = type(caller) == "table" and caller or {}
  caller_data.kind = context.kind
  caller_data.session = context.session
  caller_data.instance_id = context.instance_id
  return handler(args or {}, caller_data)
end

-- One row per word, Rust's own bindings included (`script.rs`'s `WORDS`
-- populates this table before this file loads) — `remuda doc` reads it.
local function register(name, about, signature)
  remuda._registry[name] = { name = name, about = about, signature = signature }
end
if keymaps then
  register("define_key", "Declare a contextual UI key, native action and generated help.", "define_key(spec) -> nil")
  register("rebind", "Atomically replace an action's key in its context.", "rebind(context, action, key) -> nil")
  register("unbind", "Remove an effective contextual UI binding.", "unbind(context, key) -> nil")
  register("keymap_snapshot", "Effective UI bindings and startup readiness; refresh by reopening the UI.", "keymap_snapshot() -> table")
end
register("db.capabilities", "Report optional remuda.db.open features. A core without this function predates the capability query, so do not assume must_exist is honored.", "db.capabilities() -> table")
register("db.open", "Open (creating if needed, unless opts.must_exist is true) database NAME in the running mod's namespace: <state>/remuda/db/MOD/NAME.db. NAME is a plain identifier. opts may set max_bytes (default 64 MiB, at most 1 GiB), timeout_ms per statement (default 1000, at most 10000) and max_rows per query (default 10000, at most 100000). opts.migrations = true applies the mod's migrations/NAME/NNNN_x.up.sql steps (or pass an array of {name, up, down}); opts.must_exist = true refuses a missing database instead of creating it; see docs/lua.md. The handle has query(sql, params) -> rows, exec(sql, params) -> changes, batch(sql) -> true, limits() and close(); params is an array of nil, boolean, number or string. Failures return nil and a reason starting with no_mod, io, sql, too_large, timeout, too_many_rows, denied (ATTACH, DETACH and most PRAGMAs), migration, too_new, drift, foreign_key or closed. Outside a mod's own code it returns nil, 'no_mod: ...'.", "db.open(name [, opts]) -> db | nil, reason")
register("after", "Run a callback once after a delay without blocking the Lua image; cancel with handle:cancel().", "after(seconds, fn) -> handle")
register("every", "Run a callback periodically without blocking the Lua image; cancel with handle:cancel(). If a callback finishes late, the next tick comes one interval after it ends, so the phase shifts and ticks do not burst to catch up.", "every(seconds, fn) -> handle")
register("tools", "The `remuda.tool` registry table, keyed by tool name.", "table")
register("_extension_commands", "Handlers registered for installed mod commands.", "table")
register("extension_command", "Register a handler for an installed mod command. Its caller table includes advisory daemon-derived kind, session and instance_id fields, plus forwarded env/stdin values; kind outside does not establish operator identity.", "extension_command(name, handler(args, caller)) -> nil")
register("_dispatch_extension_command", "Dispatch arguments and caller context to a loaded mod command handler.", "_dispatch_extension_command(name, args, caller) -> value")
register("_exec_commands", "Load a mod and run its optional commands hook without starting it; legacy mods keep their existing start behavior.", "_exec_commands(name) -> nil")

-- #394: a mod subcommand loads its mod on first use, so the first command
-- after an install works. OWNER names an installed mod (`exec` resolves
-- nothing else, never a path). A failed load leaves no handler behind.
-- ponytail: no wait for a declared `ready` callback; if a handler ever needs
-- readiness, load from the CLI instead (probe, `remuda exec`, dispatch).
function remuda._load_extension_command(name, owner, refresh)
  local registered = remuda._extension_commands[name] ~= nil
  if registered and not refresh then return false end
  local loaded, err = pcall(remuda._exec_commands, owner, refresh)
  if loaded and remuda._extension_commands[name] then return not registered end
  if not registered then
    remuda._extension_commands[name], extension_command_owners[name] = nil, nil
  end
  local reason = loaded and ("it did not register the command " .. tostring(name))
    or tostring(err):match("^[^\n]*")
  remuda.fail("remuda: mod " .. tostring(owner) .. " could not be loaded: " .. reason
    .. "\nNext: remuda mod info " .. tostring(owner))
end
register("_load_extension_command", "Load the installed mod that owns a mod command unless its handler is already registered. Fails with one line and a Next: line when the mod cannot be loaded.", "_load_extension_command(name, owner) -> boolean")
register("pending", "Return a bounded handle for an extension command's deferred result, including secret and visible line prompts.", "pending({timeout?, on_cancel?}) -> handle")
register("_pending_create", "Create a private pending reply handle.", "_pending_create(timeout?) -> id, handle")
register("_pending_events", "Drain pending completion and cancellation notifications.", "_pending_events() -> {{id, reason?}...}")

local pending_cancel_handlers = {}
local pending_secret_handlers = {}
local pending_line_handlers = {}
local function new_pending_handle(timeout, on_cancel)
  local id, native_handle = remuda._pending_create(timeout)
  if on_cancel then pending_cancel_handlers[id] = on_cancel end
  local handle = {}
  handle.__remuda_pending_handle = native_handle
  function handle:resolve(...) return native_handle:resolve(...) end
  function handle:reject(...) return native_handle:reject(...) end
  function handle:prompt_secret(prompt)
    if type(prompt) ~= "table" or type(prompt.label) ~= "string" or type(prompt.callback) ~= "function" then
      error("prompt_secret needs a label and callback", 2)
    end
    local prompt_id = native_handle:prompt_secret(prompt.label)
    local callbacks = pending_secret_handlers[id] or {}
    pending_secret_handlers[id] = callbacks
    callbacks[prompt_id] = prompt.callback
    return prompt_id
  end
  function handle:prompt_line(prompt)
    if type(prompt) ~= "table" or type(prompt.label) ~= "string" or type(prompt.callback) ~= "function" then
      error("prompt_line needs a label and callback", 2)
    end
    if prompt.default ~= nil and type(prompt.default) ~= "string" then
      error("prompt_line default must be a string", 2)
    end
    if prompt.preface ~= nil and type(prompt.preface) ~= "string" then
      error("prompt_line preface must be a string", 2)
    end
    local prompt_id = native_handle:prompt_line(prompt.label, prompt.default, prompt.preface)
    local callbacks = pending_line_handlers[id] or {}
    pending_line_handlers[id] = callbacks
    callbacks[prompt_id] = prompt.callback
    return prompt_id
  end
  return handle
end
function remuda.pending(options)
  if type(options) ~= "table" then
    error("pending needs an options table", 2)
  end
  local timeout = options.timeout
  if timeout ~= nil and (type(timeout) ~= "number" or timeout <= 0 or timeout > 300) then
    error("pending timeout must be a positive number no greater than 300 seconds", 2)
  end
  local on_cancel = options.on_cancel
  if on_cancel ~= nil and type(on_cancel) ~= "function" then
    error("pending on_cancel must be a function", 2)
  end
  return new_pending_handle(timeout, on_cancel)
end

local function deliver_prompts(handlers, events, field)
  for _, event in ipairs(events) do
    local callbacks = handlers[event.id]
    local callback = callbacks and callbacks[event.prompt_id]
    if callbacks then
      callbacks[event.prompt_id] = nil
      if next(callbacks) == nil then handlers[event.id] = nil end
    end
    if callback then
      local ok = pcall(callback, event[field], event.error)
      if not ok then
        io.stderr:write("remuda.pending prompt callback failed\n")
      end
    end
  end
end

local function deliver_pending_events()
  for _, event in ipairs(remuda._pending_events()) do
    local callback = pending_cancel_handlers[event.id]
    pending_cancel_handlers[event.id] = nil
    pending_secret_handlers[event.id] = nil
    pending_line_handlers[event.id] = nil
    if event.reason and callback then
      local ok, err = pcall(callback, event.reason)
      if not ok then
        io.stderr:write("remuda.pending on_cancel failed: " .. tostring(err) .. "\n")
      end
    end
  end
  deliver_prompts(pending_secret_handlers, remuda._pending_secret_events(), "secret")
  deliver_prompts(pending_line_handlers, remuda._pending_line_events(), "line")
end
_G.__remuda_pending_tick = deliver_pending_events

-- Required names first (a caller's own order, via `needs`), then everything
-- else marked optional — the same order a hand-written signature would use.
local function arg_list(args, needs)
  local seen, parts = {}, {}
  for _, key in ipairs(needs) do
    parts[#parts + 1] = key
    seen[key] = true
  end
  local rest = {}
  for key in pairs(args) do
    if not seen[key] then rest[#rest + 1] = key end
  end
  table.sort(rest)
  for _, key in ipairs(rest) do
    parts[#parts + 1] = key .. "?"
  end
  return table.concat(parts, ", ")
end

-- Every word answers a call, so a tool defined today is a primitive tomorrow.
local speech = {
  __call = function(word, arguments, caller) return word.run(arguments or {}, caller) end,
  __tostring = function(word) return "tool " .. word.name end,
}

local function validate_tool_name(spec)
  if type(spec) ~= "table" then
    error("a tool declaration must be a table", 3)
  end
  local name = spec.name
  if type(name) ~= "string" or name == "" then
    error("a tool needs a name", 3)
  end
  -- A description is what a model chooses from, so an unusable one is refused
  -- here rather than served and never called.
  if type(spec.about) ~= "string" or #spec.about < 20 then
    error("tool " .. name .. " needs an `about` long enough to choose from", 3)
  end
  if type(spec.run) ~= "function" then
    error("tool " .. name .. " needs a `run` function", 3)
  end
  return name
end

local function validate_tool_args(args, needs)
  if type(args) ~= "table" or type(needs) ~= "table" then
    error("tool args and needs must be tables", 3)
  end
  for key, description in pairs(args) do
    if type(key) ~= "string" or type(description) ~= "string" then
      error("tool argument names and descriptions must be strings", 3)
    end
  end
end

local function validate_tool_needs(name, args, needs)
  for key in pairs(needs) do
    if type(key) ~= "number" or key % 1 ~= 0 or key < 1 or key > #needs then
      error("tool needs must be a dense array", 3)
    end
  end
  for _, key in ipairs(needs) do
    if type(key) ~= "string" or args[key] == nil then
      error("tool " .. name .. " needs `" .. key .. "` but never describes it", 3)
    end
  end
end

-- Define a word and export it as an MCP tool. `args` maps each argument to a
-- description a model reads; `needs` lists the ones that are not optional.
-- Redefining an existing word replaces it.
local function make_tool(spec)
  local name = validate_tool_name(spec)
  local args = spec.args or {}
  local needs = spec.needs or {}
  validate_tool_args(args, needs)
  validate_tool_needs(name, args, needs)
  local word = setmetatable({
    name = name,
    about = spec.about,
    args = args,
    needs = needs,
    run = spec.run,
  }, speech)
  return word
end

function remuda.tool(spec)
  local word = make_tool(spec)
  local owner = current_owner
  if owner then
    local run = word.run
    word.run = function(arguments, caller) return with_owner(owner, run, arguments, caller) end
  end
  remuda.tools[word.name] = word
  module_tool_owners[word.name] = owner
  register(word.name, word.about, word.name .. "(" .. arg_list(word.args, word.needs) .. ") -> string")
  return word
end
register("tool", "Define a word and export it as an MCP tool.", "tool(spec) -> word")

-- Keyed by HANDLE, not name — two schedules may share a label, or carry
-- none. A Lua table is a legal table key, and the handle already is one, so
-- there is no separate id to keep in sync with it.
remuda.schedules = {}
register("schedules", "The `remuda.schedule` registry table, keyed by the handle `schedule()` returned.", "table")

-- Keyed by NAME, unlike `remuda.schedules` above — an unnamed schedule has no
-- key to count under, so `_run_due_schedules` skips it rather than index a
-- table with nil.
remuda._schedule_fire_counts = {}
register(
  "_schedule_fire_counts",
  "Internal named-schedule fire counts. Read via `schedule_fires()`.",
  "table"
)

local Schedule = {}
Schedule.__index = Schedule
local schedule_clock_now = 0

local function invalid_delay(after)
  return after ~= nil and (type(after) ~= "number" or after < 0 or after ~= after or after == math.huge)
end

local function validate_schedule(spec)
  if spec.name ~= nil and (type(spec.name) ~= "string" or spec.name == "") then
    error("a schedule's name, when given, must be a non-empty string", 3)
  end
  if type(spec.every) ~= "number" or spec.every <= 0 then
    error("a schedule needs a positive `every` (seconds)", 3)
  end
  if invalid_delay(spec.after) then
    error("a schedule's `after`, when given, must be a finite non-negative number of seconds", 3)
  end
  if type(spec.run) ~= "function" then
    error("a schedule needs a `run` function", 3)
  end
end

-- Schedules are multi-registrant, using the same split as `remuda.tool`:
-- native code provides the fixed tick while this table owns the interval and
-- callback behavior. Schedules do not survive a daemon restart.
--
-- NAME is an optional label, never an identity — two mods (or one,
-- twice) may register under the same name without one silently replacing
-- the other, the gap measured on 09-13. Ownership is the returned handle;
-- only `remuda.cancel(handle)` removes it.
function remuda.schedule(spec)
  validate_schedule(spec)
  local owner = current_owner
  local handle = setmetatable({ name = spec.name }, Schedule)
  -- With no `after`, last_run=0 preserves the daemon-uptime-dependent first
  -- firing. An explicit delay instead anchors the first deadline at creation.
  local last_run = spec.after == nil and 0 or schedule_clock_now + spec.after - spec.every
  remuda.schedules[handle] = {
    name = spec.name,
    every = spec.every,
    run = owner and function(...) return with_owner(owner, spec.run, ...) end or spec.run,
    last_run = last_run,
    owner = owner,
  }
  return handle
end
register("schedule", "Register a periodic callback, run every `every` seconds; optional `after` sets the first firing delay from creation. Without it, the first firing depends on daemon uptime.", "schedule(spec) -> handle")

-- A no-op on an already-cancelled or unrecognized handle — a caller racing
-- its own cancel, or cancelling twice, gets silence rather than an error for
-- something that already happened.
function remuda.cancel(handle)
  remuda.schedules[handle] = nil
end
register("cancel", "Cancel a schedule by the handle `schedule()` returned.", "cancel(handle) -> nil")

local pending_expects = {}
local expect_clock_now
local function branch_matches(branch, screen)
  local matcher = branch.match
  if type(matcher) == "function" then return not not matcher(screen) end
  if type(matcher) == "string" then return screen:find(matcher) ~= nil end
  return false
end
local function run_expect_action(branch, screen, handle)
  local action = branch.action
  if type(action) == "function" then return action(screen, handle) end
  if type(action) == "string" then action = { action } end
  if type(action) == "table" then
    for _, key in ipairs(action) do remuda.key(handle.session, key) end
    return
  end
  if action ~= nil then error("expect branch action must be a function or key list", 0) end
end

local function expect_error(handle, err, screen)
  local state, options = handle.state, handle.options
  state.status, state.error = "error", err
  if options.on_error then pcall(options.on_error, err, handle) end
  return state.status, nil, screen
end

local function expect_time(handle, now)
  if now == nil and handle.options.now then
    local ok, value = pcall(handle.options.now)
    if not ok then return nil, value end
    now = value
  end
  return now or expect_clock_now or 0
end

local function expect_due(handle, now, force)
  local state, options = handle.state, handle.options
  if not state.deadline then
    state.deadline = now + handle.timeout
    state.next_at = now + (tonumber(options.interval) or 1)
    return force
  end
  if not force and now < state.next_at then return false end
  return true
end

local function expect_action(handle, branch, index, screen, now)
  local state, options = handle.state, handle.options
  local ran, err = pcall(run_expect_action, branch, screen, handle)
  if not ran then return expect_error(handle, err, screen) end
  state.screen, state.branch, state.last_screen = screen, branch.id or index, screen
  if branch.continue then
    state.disarmed = state.disarmed or {}
    state.disarmed[index] = true
    state.next_at = now + (tonumber(options.interval) or 1)
    state.last_result = "continue"
    return "continue", state.branch, screen
  end
  state.status = "matched"
  return state.status, state.branch, screen
end

local function expect_unmatched(handle, screen, now, matched_disarmed)
  local state, options = handle.state, handle.options
  if not matched_disarmed then
    local unknown = options.unknown
    local unknown_ok, is_unknown = pcall(function()
      return (type(unknown) == "function" and unknown(screen))
        or (type(unknown) == "string" and screen:find(unknown) ~= nil)
    end)
    if not unknown_ok then return expect_error(handle, is_unknown, screen) end
    if is_unknown then
      state.status, state.screen, state.last_screen = "unknown", screen, screen
      if options.on_unknown then
        local ok, err = pcall(options.on_unknown, screen, handle)
        if not ok then state.error = err end
      end
      return state.status, nil, screen
    end
    state.last_screen = screen
  end
  if now >= state.deadline then
    state.status, state.screen = "timeout", screen
    if options.on_timeout then
      local ok, err = pcall(options.on_timeout, screen, handle)
      if not ok then state.error = err end
    end
    return state.status, nil, screen
  end
  state.next_at = now + (tonumber(options.interval) or 1)
  return "waiting", nil, screen
end

local function expect_branches(handle, screen, now)
  local state = handle.state
  local matched_disarmed = false
  for index, branch in ipairs(handle.branches) do
    local ok, matched = pcall(branch_matches, branch, screen)
    if not ok then return expect_error(handle, matched, screen) end
    if not matched and state.disarmed then
      state.disarmed[index] = nil
    elseif matched then
      if branch.continue and state.disarmed and state.disarmed[index] then
        matched_disarmed = true
      else
        return expect_action(handle, branch, index, screen, now)
      end
    end
  end
  return expect_unmatched(handle, screen, now, matched_disarmed)
end

-- One step is kept separate from the wake-up source: the current driver is
-- the one-second clock below, and a future PTY output event can call this same
-- function without changing remuda.expect's API.
local function expect_step(handle, now, force)
  local state, options = handle.state, handle.options
  if state.status ~= "pending" then return state.status, state.branch, state.screen end
  state.last_result = nil
  local time, err = expect_time(handle, now)
  if not time then return expect_error(handle, err) end
  if not expect_due(handle, time, force) then return "waiting" end
  local captured, screen = pcall(options.capture or remuda.capture, handle.session)
  if not captured then return expect_error(handle, screen) end
  if type(screen) ~= "string" then return expect_error(handle, "capture did not return a screen string") end
  return expect_branches(handle, screen, time)
end

local function expect_timing(options)
  if type(options) ~= "table" then error("expect options must be a table", 3) end
  local timeout = tonumber(options.timeout) or 30
  local interval = tonumber(options.interval) or 1
  if timeout <= 0 or interval <= 0 then error("expect timeout and interval must be positive", 3) end
  return timeout
end

function remuda.expect(session, branches, options)
  if type(session) ~= "string" or session == "" then error("expect needs a session name", 2) end
  if type(branches) ~= "table" or #branches == 0 then error("expect needs at least one branch", 2) end
  options = options or {}
  local timeout = expect_timing(options)
  local handle = {
    session = session,
    branches = branches,
    options = options,
    timeout = timeout,
    state = { status = "pending" },
  }
  function handle:cancel()
    if self.state.status == "pending" then self.state.status = "cancelled" end
  end
  pending_expects[#pending_expects + 1] = handle
  return handle
end
register("expect", "Watch a session asynchronously. Branches match a Lua pattern or predicate and run a key list or callback; `continue` keeps watching. Options accept a bounded timeout and unknown-screen matcher/callback.", "expect(session, branches, options?) -> handle")

local function expect_tick(now)
  expect_clock_now = now or expect_clock_now or 0
  local keep = {}
  for _, handle in ipairs(pending_expects) do
    if handle.state.status == "pending" then
      local ok, err = pcall(expect_step, handle, now)
      if not ok then
        handle.state.status, handle.state.error = "error", err
        if handle.options.on_error then pcall(handle.options.on_error, err, handle) end
      end
      if handle.state.status == "pending" then keep[#keep + 1] = handle end
    end
  end
  pending_expects = keep
end

local function expect_output(name)
  local keep = {}
  for _, handle in ipairs(pending_expects) do
    if handle.state.status == "pending" then
      if handle.session == name then
        local ok, err = pcall(expect_step, handle, expect_clock_now, true)
        if not ok then
          handle.state.status, handle.state.error = "error", err
          if handle.options.on_error then pcall(handle.options.on_error, err, handle) end
        end
      end
      if handle.state.status == "pending" then keep[#keep + 1] = handle end
    end
  end
  pending_expects = keep
end

local function option_label(line)
  local markers = { "│", "┃", "❯", "›", ">" }
  line = line:gsub("^%s+", "")
  for _ = 1, #markers do
    local stripped = false
    for _, marker in ipairs(markers) do
      if line:sub(1, #marker) == marker then
        line = line:sub(#marker + 1):gsub("^%s+", "")
        stripped = true
        break
      end
    end
    if not stripped then break end
  end
  return line:match("^%s*(%d+)[%.)]%s*(.-)%s*$")
end

function remuda.expect_option(screen, matches)
  if type(screen) ~= "string" or type(matches) ~= "function" then return nil end
  local found
  for line in (screen .. "\n"):gmatch("(.-)\n") do
    local number, label = option_label(line)
    if number and matches(label) then
      if found then return nil end
      found = number
    end
  end
  return found
end
register("expect_option", "Pick a unique numbered menu option by its label.", "expect_option(screen, label_predicate) -> number|nil")

local function tick_expectations(now)
  -- Expectations are advanced from the same native one-second clock. A
  -- future PTY output event may call this local directly to reduce latency.
  -- Preserve expectation-specific injected clocks: nil here lets each
  -- expectation's options.now() supply its own time, while schedule_now is
  -- the fallback clock only for periodic schedules.
  local expect_ok, expect_err = pcall(expect_tick, now)
  if not expect_ok and io and io.stderr then
    io.stderr:write("remuda.expect tick failed: " .. tostring(expect_err) .. "\n")
  end
end

-- Called once per native tick with the current time (seconds, native's
-- clock). Fires every schedule whose own interval has elapsed since ITS OWN
-- last run — native never sees or compares an individual interval itself.
function remuda._take_due_schedules(now)
  deliver_pending_events()
  local schedule_now = now or expect_clock_now or schedule_clock_now
  schedule_clock_now = schedule_now
  tick_expectations(now)
  -- Snapshot the handles, as `emit` does: a run() that schedules must not add
  -- keys mid-`pairs` (undefined in Lua). A cancel mid-tick still takes effect.
  local handles = {}
  for handle in pairs(remuda.schedules) do
    handles[#handles + 1] = handle
  end
  local due = {}
  for _, handle in ipairs(handles) do
    local schedule = remuda.schedules[handle]
    if schedule and schedule_now - schedule.last_run >= schedule.every then
      schedule.last_run = schedule_now
      if schedule.name then
        remuda._schedule_fire_counts[schedule.name] = (remuda._schedule_fire_counts[schedule.name] or 0) + 1
      end
      due[#due + 1] = { name = schedule.name or "unnamed", handle = handle }
    end
  end
  return due
end

function remuda._run_due_schedules(now)
  for _, due in ipairs(remuda._take_due_schedules(now)) do
    local schedule = remuda.schedules[due.handle]
    if schedule then
      local ok, err = pcall(schedule.run)
      if not ok then
        io.stderr:write("remuda schedule error for " .. due.name .. ": " .. tostring(err) .. "\n")
      end
    end
  end
end

function remuda._run_schedule(handle)
  local schedule = remuda.schedules[handle]
  if not schedule then return false end
  schedule.run()
  return true
end
register(
  "_run_due_schedules",
  "Fire every schedule whose interval has elapsed. Called once per native tick.",
  "_run_due_schedules(now) -> nil"
)
register(
  "_take_due_schedules",
  "Mark and return the schedules due at `now`, for the native tick to run each under its own budget.",
  "_take_due_schedules(now) -> table"
)
register("_run_schedule", "Run one schedule by handle (native tick only).", "_run_schedule(handle) -> boolean")
register("_render_sessions_snapshot", "Render the bounded session-list rows used by the local client pane; display only.", "_render_sessions_snapshot(sessions, width, selected_name, selected_id) -> rows")
-- A shallow copy, the same discipline `emit`'s own hook snapshot already
-- keeps — a caller mutating what it was handed must never reach back into
-- this table.
function remuda.schedule_fires()
  local copy = {}
  for k, v in pairs(remuda._schedule_fire_counts) do
    copy[k] = v
  end
  return copy
end
register("schedule_fires", "How many times each named schedule has fired.", "schedule_fires() -> {[name]=n}")

-- hooks: Emacs's augroup model. `on` files a callback under an event name;
-- `group` is optional on registration but required to clear by, the same
-- asymmetry augroup has — naming a group costs nothing, but clearing without
-- one would wipe every extension's hooks at once, not just the caller's own.
remuda.hooks = {}
register("hooks", "Deprecated for reading: use `hook_list`. The `remuda.on` table, keyed by event name; it becomes read-only once no mod edits it by hand.", "table")

-- Keyed by event name, counting every `emit` call for it regardless of
-- whether a hook is registered — `remuda.hooks` above only knows the events
-- someone `on`'d, not the ones only ever `emit`'d.
remuda._event_counts = {}
register("_event_counts", "Internal event-emit counts, keyed by event name. Read via `event_counts()`.", "table")

-- Emacs add-hook DEPTH: lower runs first, ties keep registration order. The
-- same (group, id) on an event replaces its hook, so `on` is idempotent.
local function source_of(fn)
  return remuda._function_source and remuda._function_source(fn) or nil
end

local function add_hook(event, entry)
  local hooks = remuda.hooks[event] or {}
  remuda.hooks[event] = hooks
  if entry.id ~= nil then
    for i = #hooks, 1, -1 do
      if hooks[i].id == entry.id and hooks[i].group == entry.group then table.remove(hooks, i) end
    end
  end
  local at = #hooks + 1
  while at > 1 and (hooks[at - 1].depth or 0) > entry.depth do at = at - 1 end
  table.insert(hooks, at, entry)
end

function remuda.on(event, fn, opts)
  if type(event) ~= "string" or event == "" then
    error("a hook needs an event name", 2)
  end
  if type(fn) ~= "function" then
    error("a hook needs a function", 2)
  end
  opts = opts or {}
  if type(opts.group) == "string" and opts.group:match("^remuda%-module:") then
    error("hook groups beginning with `remuda-module:` are reserved", 2)
  end
  if opts.depth ~= nil and type(opts.depth) ~= "number" then
    error("a hook depth must be a number", 2)
  end
  add_hook(event, { fn = fn, group = opts.group, id = opts.id, depth = opts.depth or 0,
    src = source_of(fn), errors = 0, owner = current_owner })
end
register("on", "Register a callback to run when an event fires. `opts`: `group`, `id` (same group+id replaces), `depth` (-100..100, lower first).", "on(event, fn, opts?) -> nil")

remuda.on("session_output", function(name) expect_output(name) end,
  { group = "remuda.expect", id = "session-output" })

-- A snapshot, not a live reference to `remuda.hooks[event]` — a hook that
-- calls `clear_hooks` on its own group must not skip or re-run a sibling
-- still mid-iteration.
local function snapshot(event)
  remuda._event_counts[event] = (remuda._event_counts[event] or 0) + 1
  local copy = {}
  for i, hook in ipairs(remuda.hooks[event] or {}) do copy[i] = hook end
  return copy
end

-- An error is counted on its hook and logged; the caller sees "no answer".
local function call_hook(event, hook, ...)
  local result = table.pack(pcall(hook.fn, ...))
  if result[1] then return true, table.unpack(result, 2, result.n) end
  hook.errors, hook.last_error = (hook.errors or 0) + 1, tostring(result[2])
  local who = (hook.group or hook.id) and (" [" .. tostring(hook.group) .. "/" .. tostring(hook.id) .. "]") or ""
  io.stderr:write("remuda hook error for " .. event .. who .. ": " .. hook.last_error .. "\n")
  if remuda._lifecycle_start_active then
    error(hook.last_error, 0)
  end
  return false
end

function remuda.emit(event, ...)
  for _, hook in ipairs(snapshot(event)) do call_hook(event, hook, ...) end
end
register("emit", "Fire an event, running every hook registered for it.", "emit(event, ...) -> nil")

function remuda.emit_until_success(event, ...)
  for _, hook in ipairs(snapshot(event)) do
    local ok, value = call_hook(event, hook, ...)
    if ok and value ~= nil then return value end
  end
  return nil
end
register("emit_until_success", "Fire an event until a hook returns non-nil, and return that value. An erroring hook is no answer.", "emit_until_success(event, ...) -> value?")

function remuda.emit_until_failure(event, ...)
  for _, hook in ipairs(snapshot(event)) do
    local ok, value = call_hook(event, hook, ...)
    if ok and value == false then return false end
  end
  return true
end
register("emit_until_failure", "Fire an event until a hook returns false (a veto). An erroring hook is no answer, never a veto.", "emit_until_failure(event, ...) -> boolean")

function remuda.emit_filter(event, value, ...)
  for _, hook in ipairs(snapshot(event)) do
    local ok, result = call_hook(event, hook, value, ...)
    if ok and result ~= nil then value = result end
  end
  return value
end
register("emit_filter", "Thread a value through each hook as `hook(value, ...)`; nil or an error leaves it unchanged.", "emit_filter(event, value, ...) -> value")

function remuda.hook_list(event)
  local events = {}
  for name in pairs(remuda.hooks) do
    if event == nil or name == event then events[#events + 1] = name end
  end
  table.sort(events)
  local rows = {}
  for _, name in ipairs(events) do
    for _, hook in ipairs(remuda.hooks[name]) do
      rows[#rows + 1] = { event = name, group = hook.group, id = hook.id, depth = hook.depth or 0,
        owner = hook.owner, src = hook.src, errors = hook.errors or 0, last_error = hook.last_error }
    end
  end
  return rows
end
register("hook_list", "Copies of the registered hooks, for one event or all, in run order.", "hook_list(event?) -> {{event, group, id, depth, owner, src, errors, last_error}...}")

-- advice: nadvice semantics on a function stored at a named path under
-- `remuda` (hook-design §2). The first `advise` keeps the slot's function as
-- the base and installs a trampoline; the chain runs by depth, -100
-- outermost. Locals have no address, so they are not advisable.
local advised = {} -- path -> { base, trampoline, list }
local ADVICE_KINDS = {
  around = function(fn, next, ...) return fn(next, ...) end,
  before = function(fn, next, ...) fn(...) return next(...) end,
  after = function(fn, next, ...)
    local result = table.pack(next(...))
    fn(...)
    return table.unpack(result, 1, result.n)
  end,
  override = function(fn, _, ...) return fn(...) end,
  filter_args = function(fn, next, ...) return next(fn(...)) end,
  filter_return = function(fn, next, ...) return fn(next(...)) end,
  before_while = function(fn, next, ...)
    local ok = fn(...)
    if not ok then return ok end
    return next(...)
  end,
  before_until = function(fn, next, ...)
    local early = fn(...)
    if early then return early end
    return next(...)
  end,
}

local function advice_slot(path)
  if type(path) ~= "string" or not path:match("^remuda%.[%w_%.]+$") then
    error("an advice path names a function under `remuda`, e.g. remuda._butler_notify", 3)
  end
  local parent, key = remuda, nil
  local rest = path:sub(#"remuda." + 1)
  for part in rest:gmatch("[^.]+") do
    if key ~= nil then
      parent = parent[key]
      if type(parent) ~= "table" then error("no table at " .. path, 3) end
    end
    key = part
  end
  return parent, key
end

local function run_chain(path, entry, index, ...)
  local advice = entry.list[index]
  if not advice then return entry.base(...) end
  local next = function(...) return run_chain(path, entry, index + 1, ...) end
  local result = table.pack(pcall(ADVICE_KINDS[advice.how], advice.fn, next, ...))
  if result[1] then return table.unpack(result, 2, result.n) end
  local err = result[2]
  if type(err) == "string" then
    err = err .. "\n<- advice " .. advice.id .. " (" .. advice.how .. ", depth " .. advice.depth
      .. ") on " .. path .. (advice.owner and (" [" .. advice.owner .. "]") or "")
  end
  error(err, 0)
end

-- Each installed trampoline runs a frozen copy of the chain and base it was
-- built from (Emacs-like). A caller that captured an older trampoline, such
-- as the `local orig = remuda.f; function remuda.f(...) return orig(...) end`
-- idiom, runs that older composition instead of recursing into the new one.
local trampolines = setmetatable({}, { __mode = "k" })
local function compose(path, entry)
  local frozen = { base = entry.base, list = { table.unpack(entry.list) } }
  local trampoline = function(...) return run_chain(path, frozen, 1, ...) end
  trampolines[trampoline] = true
  entry.trampoline = trampoline
  return trampoline
end

-- Put a trampoline back in the slot, adopting a function that replaced it as
-- the new base: a mod that redefines an advised function keeps its advice,
-- as `defalias` respects advice. One of our own trampolines is never adopted.
local function reattach(path, entry)
  local parent, key = advice_slot(path)
  local current = parent[key]
  if current == entry.trampoline then return end
  if current == nil then -- the function is gone, and its advice with it
    advised[path] = nil
    return
  end
  if type(current) == "function" and not trampolines[current] then entry.base = current end
  parent[key] = compose(path, entry)
end
function remuda._advice_reattach()
  for path, entry in pairs(advised) do pcall(reattach, path, entry) end
end
register("_advice_reattach", "Re-install advice trampolines over redefined functions. Called after each mod load.", "_advice_reattach() -> nil")

local function validate_advice(how, fn, opts)
  if not ADVICE_KINDS[how] then error("unknown advice kind " .. tostring(how), 3) end
  if type(fn) ~= "function" then error("advice needs a function", 3) end
  if type(opts.id) ~= "string" or opts.id == "" then error("advice needs an id", 3) end
  if opts.depth ~= nil and type(opts.depth) ~= "number" then error("an advice depth must be a number", 3) end
end

function remuda.advise(path, how, fn, opts)
  opts = opts or {}
  local parent, key = advice_slot(path)
  validate_advice(how, fn, opts)
  local entry = advised[path]
  if not entry then
    if type(parent[key]) ~= "function" then error("no function at " .. path .. " to advise", 2) end
    entry = { list = {} }
    entry.base = parent[key]
    advised[path] = entry
  end
  for i = #entry.list, 1, -1 do
    if entry.list[i].id == opts.id then table.remove(entry.list, i) end
  end
  local advice = { id = opts.id, how = how, fn = fn, depth = opts.depth or 0, owner = current_owner }
  local at = #entry.list + 1
  while at > 1 and entry.list[at - 1].depth > advice.depth do at = at - 1 end
  table.insert(entry.list, at, advice)
  entry.trampoline = nil -- the chain changed: always compose afresh
  reattach(path, entry)
end
register("advise", "Wrap the function at a `remuda.*` path. `how`: around|before|after|override|filter_args|filter_return|before_while|before_until. `opts`: `id` (required; same id replaces), `depth` (-100 outermost).", "advise(path, how, fn, opts) -> nil")

function remuda.unadvise(path, id)
  local entry = advised[path]
  if not entry then return end
  for i = #entry.list, 1, -1 do
    if entry.list[i].id == id then table.remove(entry.list, i) end
  end
  local parent, key = advice_slot(path)
  if #entry.list == 0 then
    if trampolines[parent[key]] then parent[key] = entry.base end
    advised[path] = nil
  elseif trampolines[parent[key]] then
    parent[key] = compose(path, entry)
  end
end
register("unadvise", "Remove the advice with this id from a path; the last one removed restores the original.", "unadvise(path, id) -> nil")

function remuda.advice_member(path, id)
  for _, advice in ipairs(advised[path] and advised[path].list or {}) do
    if advice.id == id then return true end
  end
  return false
end
register("advice_member", "Whether advice with this id is on a path.", "advice_member(path, id) -> boolean")

function remuda.advice_list(path)
  local paths = {}
  for name in pairs(advised) do
    if path == nil or name == path then paths[#paths + 1] = name end
  end
  table.sort(paths)
  local rows = {}
  for _, name in ipairs(paths) do
    for _, advice in ipairs(advised[name].list) do
      rows[#rows + 1] = { path = name, id = advice.id, how = advice.how, depth = advice.depth, owner = advice.owner }
    end
  end
  return rows
end
register("advice_list", "Copies of the advice on one path or all, outermost first.", "advice_list(path?) -> {{path, id, how, depth, owner}...}")

-- For the module loader: every advice entry, to restore after a failed
-- start; and dropping one owner's advice on reload.
local function snapshot_advice()
  local saved = {}
  for path, entry in pairs(advised) do
    saved[path] = { entry = entry, base = entry.base, list = { table.unpack(entry.list) } }
  end
  return saved
end
local function restore_advice(saved)
  for path in pairs(advised) do
    if not saved[path] then
      local list = advised[path].list
      for i = #list, 1, -1 do remuda.unadvise(path, list[i].id) end
    end
  end
  for path, snap in pairs(saved) do
    snap.entry.base, snap.entry.list = snap.base, snap.list
    advised[path] = snap.entry
    -- Install the restored composition outright: the slot may hold the
    -- failed start's trampoline, which must not become the base.
    local found, parent, key = pcall(advice_slot, path)
    if found then parent[key] = compose(path, snap.entry) end
  end
end
local function drop_owned_advice(owner)
  for path, entry in pairs(advised) do
    for i = #entry.list, 1, -1 do
      if entry.list[i].owner == owner then remuda.unadvise(path, entry.list[i].id) end
    end
  end
end

-- A shallow copy, the same discipline `emit` itself already keeps for its own
-- hook snapshot above — a caller mutating what it was handed must never
-- reach back into this table.
function remuda.event_counts()
  local copy = {}
  for k, v in pairs(remuda._event_counts) do
    copy[k] = v
  end
  return copy
end
register("event_counts", "How many times each event has been emitted.", "event_counts() -> {[event]=n}")

-- Every hook in GROUP, across every event — an augroup clears as a unit
-- regardless of which events its members are on, so one extension's cleanup
-- can never reach a hook another extension (or group) registered.
function remuda.clear_hooks(opts)
  opts = opts or {}
  if opts.group == nil then
    error("clear_hooks needs a `group` — clearing every hook at once is not offered", 2)
  end
  if type(opts.group) == "string" and opts.group:match("^remuda%-module:") then
    error("hook groups beginning with `remuda-module:` are reserved", 2)
  end
  for event, hooks in pairs(remuda.hooks) do
    local kept = {}
    for _, hook in ipairs(hooks) do
      if hook.group ~= opts.group then
        kept[#kept + 1] = hook
      end
    end
    remuda.hooks[event] = kept
  end
end
register("clear_hooks", "Remove every hook registered under a group.", "clear_hooks(opts) -> nil")

-- An owned, ordered registry (VS Code `contributes`): a host defines a point,
-- extensions fill it. A mod's declared entries are replaced on reload.
local contributions = {}

-- Shallow: nested tables stay shared, but no caller can rewrite a field or
-- `order` of a stored entry, including another mod's owned one.
local function shallow_copy(entry)
  local copy = {}
  for key, value in pairs(entry) do copy[key] = value end
  return copy
end

local function contribution_problem(point, id, entry)
  if type(point) ~= "string" or point == "" then return "a contribution needs a point name" end
  if type(id) ~= "string" or id == "" then return "a contribution needs an id" end
  if type(entry) ~= "table" then return "a contribution entry must be a table" end
  if entry.order ~= nil and type(entry.order) ~= "number" then return "a contribution order must be a number" end
end

function remuda.contribute(point, id, entry)
  local problem = contribution_problem(point, id, entry)
  if problem then error(problem, 2) end
  local existing = contributions[point] and contributions[point][id]
  if existing and existing.owner ~= nil and existing.owner ~= current_owner then
    error("contribution " .. point .. "/" .. id .. " is owned by mod " .. existing.owner
      .. "; mod " .. tostring(current_owner or "<outside lifecycle>") .. " cannot replace it", 2)
  end
  contributions[point] = contributions[point] or {}
  contributions[point][id] = { owner = current_owner, entry = shallow_copy(entry) }
end
register("contribute", "Fill an extension point: the same owner can replace its entry; another mod cannot. `entry.order` sorts (default 0).", "contribute(point, id, entry) -> nil")

function remuda.contributions(point)
  local rows = {}
  for id, item in pairs(contributions[point] or {}) do
    rows[#rows + 1] = { id = id, owner = item.owner, entry = shallow_copy(item.entry) }
  end
  table.sort(rows, function(a, b)
    local left, right = a.entry.order or 0, b.entry.order or 0
    if left ~= right then return left < right end
    return a.id < b.id
  end)
  return rows
end
register("contributions", "A point's entries as {id, owner, entry} rows, entry a shallow copy, by entry.order then id.", "contributions(point) -> {{id, owner, entry}...}")

-- Opt-in lifecycle-managed mods keep their initialized state in the image and
-- declare registrations as data. Reload stages the declaration and migrations
-- before replacing the mod's hook group and tools.
local modules = {}
remuda._module_resume_supported = true
register("_module_resume_supported", "Whether rollback supports a cached resume callback without clearing restored registrations.", "_module_resume_supported: boolean")
local field_owners = {}

local function registration_set(items)
  local set = {}
  for _, item in ipairs(items or {}) do set[item] = true end
  return set
end

local function remove_hooks(owned)
  for event, registered in pairs(remuda.hooks) do
    local kept = {}
    for _, hook in ipairs(registered) do
      if not owned(hook) then
        kept[#kept + 1] = hook
      end
    end
    remuda.hooks[event] = kept
  end
end

local function remove_commands(name)
  for command, owner in pairs(extension_command_owners) do
    if owner == name then remuda._extension_commands[command], extension_command_owners[command] = nil, nil end
  end
end

local function remove_fields(name)
  for key, owner in pairs(field_owners) do
    if owner == name then remuda[key], field_owners[key] = nil, nil end
  end
end

local function remove_contributions(name, keep)
  for _, items in pairs(contributions) do
    for id, item in pairs(items) do
      if item.owner == name and not keep[item] then items[id] = nil end
    end
  end
end

local function remove_advice(name, declared_advice)
  for path, entry in pairs(advised) do
    for index = #entry.list, 1, -1 do
      local advice = entry.list[index]
      if advice.owner == name and not declared_advice[advice] then
        remuda.unadvise(path, advice.id)
      end
    end
  end
end

local function remove_schedules(name, declared_schedules)
  for handle, schedule in pairs(remuda.schedules) do
    if schedule.owner == name and not declared_schedules[handle] then remuda.cancel(handle) end
  end
end

local function remove_tools(name, declared_tools)
  for tool_name, owner in pairs(module_tool_owners) do
    if owner == name and not declared_tools[tool_name] then
      remuda.tools[tool_name], remuda._registry[tool_name], module_tool_owners[tool_name] = nil, nil, nil
    end
  end
end

-- Rollback restores the old activation's declared registrations from the
-- snapshot. Its start() must rebuild only the imperative registrations it
-- created, so discard those owner-tagged effects before running it again.
local function clear_imperative_module_registrations(name, activation)
  cancel_owner_timers(name)
  if keymaps then keymaps.drop(name) end
  remove_hooks(function(hook) return hook.owner == name end)
  remove_schedules(name, registration_set(activation.schedules))
  remove_tools(name, registration_set(activation.tools))
  remove_advice(name, registration_set(activation.advice))
  remove_contributions(name, registration_set(activation.contributions))
  remove_commands(name)
  remove_fields(name)
end

local function stop_module_activation(name, module)
  if not module or not module.stop or module.stopped
    or (module.start and not module.start_attempted) then return end
  module.stopped = true
  local ok, err = pcall(module.stop, module.state)
  if not ok then
    io.stderr:write("remuda module stop error for " .. name .. ": " .. tostring(err) .. "\n")
  end
end

-- #145: a lifecycle mod sees `remuda` through a proxy, so its assignments
-- come here. It may create new top-level fields, which it then owns; core's
-- (named in `core_fields` once this file has loaded) and another mod's are
-- refused. A field left by a legacy exec, unowned, is adopted only in the
-- mod's own namespace.
local core_fields = {}
local function in_module_namespace(name, key)
  return key:sub(1, #name + 2) == "_" .. name .. "_" or key:sub(1, #name + 1) == name .. "_"
end

local function set_module_field(name, key, value)
  if type(key) ~= "string" then error("mod " .. name .. " may only set string-named remuda fields", 2) end
  if core_fields[key] then
    error("mod " .. name .. " cannot replace remuda." .. key .. ", which core owns", 2)
  end
  local owner = field_owners[key]
  if owner and owner ~= name then
    error("mod " .. name .. " cannot replace remuda." .. key .. ", which mod " .. owner .. " owns", 2)
  end
  -- An unowned field that already exists (left by a legacy exec) is adopted
  -- only in the mod's own namespace, remuda._NAME_* or remuda.NAME_*.
  if not owner and remuda[key] ~= nil and not in_module_namespace(name, key) then
    error("mod " .. name .. " cannot take over remuda." .. key .. ": it may adopt existing fields"
      .. " only under remuda._" .. name .. "_* or remuda." .. name .. "_*", 2)
  end
  field_owners[key] = value ~= nil and name or nil
  remuda[key] = value
end
remuda._module_set_field = set_module_field

local function clone_module_state(value, seen)
  local kind = type(value)
  if kind == "nil" or kind == "boolean" or kind == "number" or kind == "string" then
    return value
  end
  if kind ~= "table" then
    error("module state migrations only support plain tables and scalar values", 0)
  end
  if getmetatable(value) ~= nil then
    error("module state migrations cannot clone tables with metatables", 0)
  end
  seen = seen or {}
  if seen[value] then return seen[value] end
  local copy = {}
  seen[value] = copy
  for key, item in pairs(value) do
    copy[clone_module_state(key, seen)] = clone_module_state(item, seen)
  end
  return copy
end

local function array_length(value, label)
  if type(value) ~= "table" then
    error(label .. " must be an array", 0)
  end
  local length = #value
  for key in pairs(value) do
    if type(key) ~= "number" or key % 1 ~= 0 or key < 1 or key > length then
      error(label .. " must be a dense array", 0)
    end
  end
  return length
end

-- Source refresh must ask the active version before replacing any registrations.
function remuda._source_refresh_check(name)
  local active = modules[name]
  if active and not active.source_refresh_ready then
    error("source refresh deferred: active mod lacks source_refresh_ready; explicitly reload it when idle before using source refresh", 0)
  end
  if active and not active.resume then
    error("source refresh deferred: active mod lacks resume; explicitly reload it when idle before using source refresh", 0)
  end
  if active and active.source_refresh_ready then
    local reason = active.source_refresh_ready(active.state)
    if reason ~= nil then error("source refresh deferred: " .. tostring(reason) .. "; retry when idle", 0) end
  end
end

local function module_version(candidate)
  if type(candidate) ~= "table" or candidate.api ~= "remuda-module-v1" then
    error("mod entry must return a remuda-module-v1 declaration", 0)
  end
  local version = candidate.state_version
  if type(version) ~= "number" or version % 1 ~= 0 or version < 1 then
    error("module state_version must be a positive integer", 0)
  end
  if type(candidate.initialize) ~= "function" then
    error("module declaration needs an initialize function", 0)
  end
  return version
end

local function validate_callbacks(candidate, keys)
  for _, key in ipairs(keys) do
    if candidate[key] ~= nil and type(candidate[key]) ~= "function" then
      error("module " .. key .. " must be a function", 0)
    end
  end
end

local function ready_timeout(candidate)
  local timeout_ms = candidate.timeout_ms
  if timeout_ms == nil then timeout_ms = 30000 end
  if candidate.ready ~= nil and (type(timeout_ms) ~= "number" or timeout_ms % 1 ~= 0
    or timeout_ms < 1 or timeout_ms > 240000) then
    error("module timeout_ms must be an integer from 1 through 240000", 0)
  end
  if candidate.ready == nil and candidate.timeout_ms ~= nil then
    error("module timeout_ms requires a ready function", 0)
  end
  return timeout_ms
end

local function prepare_hooks(candidate)
  local hooks = candidate.hooks or {}
  local hook_count = array_length(hooks, "module hooks")
  for index = 1, hook_count do
    local hook = hooks[index]
    if type(hook) ~= "table" or type(hook.event) ~= "string" or hook.event == ""
      or type(hook.run) ~= "function" then
      error("each module hook needs a non-empty event and run function", 0)
    end
  end
  return hooks, hook_count
end

local function prepare_tools(name, candidate)
  local tools = candidate.tools or {}
  local tool_count = array_length(tools, "module tools")
  local prepared_tools, tool_names, seen_tools = {}, {}, {}
  for index = 1, tool_count do
    local declared = tools[index]
    if type(declared) ~= "table" or type(declared.run) ~= "function" then
      error("each module tool needs a run function", 0)
    end
    local spec = {
      name = declared.name,
      about = declared.about,
      args = declared.args,
      needs = declared.needs,
      run = declared.run,
    }
    local word = make_tool(spec)
    if seen_tools[word.name] then
      error("module declares duplicate tool " .. word.name, 0)
    end
    seen_tools[word.name] = true
    local existing_owner = module_tool_owners[word.name]
    if remuda.tools[word.name] ~= nil and existing_owner ~= name then
      error("tool " .. word.name .. " is already registered", 0)
    end
    prepared_tools[index] = word
    tool_names[index] = word.name
  end
  return tools, prepared_tools, tool_names
end

local function valid_schedule(schedule)
  if type(schedule) ~= "table" or type(schedule.every) ~= "number" or schedule.every <= 0 then return false end
  return type(schedule.run) == "function" and not invalid_delay(schedule.after)
    and (schedule.name == nil or (type(schedule.name) == "string" and schedule.name ~= ""))
end

local function prepare_schedules(candidate)
  local schedules = candidate.schedules or {}
  local schedule_count = array_length(schedules, "module schedules")
  for index = 1, schedule_count do
    if not valid_schedule(schedules[index]) then
      error("each module schedule needs a positive every, a run function, an optional finite non-negative after, and an optional non-empty name", 0)
    end
  end
  return schedules, schedule_count
end

local function prepare_advice(candidate)
  local declared_advice = candidate.advice or {}
  local advice_count = array_length(declared_advice, "module advice")
  for index = 1, advice_count do
    local advice = declared_advice[index]
    if type(advice) ~= "table" or type(advice.run) ~= "function" or not ADVICE_KINDS[advice.how]
      or type(advice.id) ~= "string" or advice.id == "" then
      error("each module advice needs a path, a known how, an id and a run function", 0)
    end
    local found, parent, key = pcall(advice_slot, advice.path)
    if not found or type(parent[key]) ~= "function" then
      error("module advice path " .. tostring(advice.path) .. " holds no function", 0)
    end
  end
  return declared_advice, advice_count
end

local function validate_entries(name, point, entries)
  local seen = {}
  for index = 1, array_length(entries, "module contributes for " .. tostring(point)) do
    local entry = entries[index]
    local problem = contribution_problem(point, type(entry) == "table" and entry.id or nil, entry)
    if problem then error("module " .. problem, 0) end
    if seen[entry.id] then error("module declares duplicate contribution " .. point .. "/" .. entry.id, 0) end
    seen[entry.id] = true
    local existing = contributions[point] and contributions[point][entry.id]
    if existing and existing.owner ~= nil and existing.owner ~= name then
      error("contribution " .. point .. "/" .. entry.id .. " is owned by mod " .. existing.owner
        .. "; mod " .. name .. " cannot replace it", 0)
    end
  end
end

local function prepare_contributions(name, candidate)
  local contributes = candidate.contributes or {}
  if type(contributes) ~= "table" then
    error("module contributes must be a table keyed by point", 0)
  end
  for point, entries in pairs(contributes) do
    validate_entries(name, point, entries)
  end
  return contributes
end

local function module_migrations(candidate, version)
  local migrations = candidate.migrations or {}
  if type(migrations) ~= "table" then
    error("module migrations must be a table keyed by prior state version", 0)
  end
  for from, migrate in pairs(migrations) do
    if type(from) ~= "number" or from % 1 ~= 0 or from < 1 or from >= version
      or type(migrate) ~= "function" then
      error("module migrations must map prior versions to functions", 0)
    end
  end
  return migrations
end

local function module_state_for(name, candidate, previous, migrations, version)
  local state
  if previous == nil then
    state = with_owner(name, candidate.initialize)
    if type(state) ~= "table" then
      error("module initialize must return a state table", 0)
    end
  else
    if version < previous.version then
      error("module state_version cannot move backwards", 0)
    end
    state = previous.state
    for from = previous.version, version - 1 do
      local migrate = migrations[from]
      if type(migrate) ~= "function" then
        error("module is missing migration from state version " .. from, 0)
      end
      local migrated = migrate(clone_module_state(state))
      if type(migrated) ~= "table" then
        error("module migration must return a state table", 0)
      end
      state = migrated
    end
  end
  return state
end

local function snapshot_tools(name, tool_names, previous)
  local saved_tools = {}
  for _, tool_name in ipairs(tool_names) do
    saved_tools[tool_name] = { remuda.tools[tool_name], remuda._registry[tool_name], module_tool_owners[tool_name] }
  end
  for _, tool_name in ipairs(previous and previous.tools or {}) do
    saved_tools[tool_name] = { remuda.tools[tool_name], remuda._registry[tool_name], module_tool_owners[tool_name] }
  end
  for tool_name, owner in pairs(module_tool_owners) do
    if owner == name then
      saved_tools[tool_name] = { remuda.tools[tool_name], remuda._registry[tool_name], owner }
    end
  end
  return saved_tools
end

local function snapshot_schedules(name, previous)
  local saved_schedules, saved_owner_schedules = {}, {}
  for _, handle in ipairs(previous and previous.schedules or {}) do
    saved_schedules[handle] = remuda.schedules[handle]
  end
  for handle, schedule in pairs(remuda.schedules) do
    if schedule.owner == name then saved_owner_schedules[handle] = true end
  end
  return saved_schedules, saved_owner_schedules
end

local function snapshot_contributions()
  local saved_contributions = {}
  for point, items in pairs(contributions) do
    saved_contributions[point] = {}
    for id, item in pairs(items) do saved_contributions[point][id] = item end
  end
  return saved_contributions
end

local function snapshot_registrations(name, tool_names, previous)
  local saved_hooks, saved_commands = {}, {}
  local saved_keys = keymaps and keymaps.save(name)
  local saved_advice = snapshot_advice()
  local saved_fields = {}
  for key, owner in pairs(field_owners) do
    if owner == name then saved_fields[key] = remuda[key] end
  end
  for event, registered in pairs(remuda.hooks) do
    saved_hooks[event] = { table.unpack(registered) }
  end
  local saved_tools = snapshot_tools(name, tool_names, previous)
  local schedules, owned_schedules = snapshot_schedules(name, previous)
  local saved_contributions = snapshot_contributions()
  for command, owner in pairs(extension_command_owners) do
    if owner == name then saved_commands[command] = remuda._extension_commands[command] end
  end
  return {
    hooks = saved_hooks, commands = saved_commands, fields = saved_fields,
    keys = saved_keys, advice = saved_advice, tools = saved_tools,
    schedules = schedules, owned_schedules = owned_schedules, contributions = saved_contributions,
  }
end

local function replace_advice(name, saved, declared_advice, advice_count, state)
  for command in pairs(saved.commands) do
    remuda._extension_commands[command], extension_command_owners[command] = nil, nil
  end
  drop_owned_advice(name)
  if keymaps then keymaps.drop(name) end
  -- The mod's fields go too; `start` recreates the ones it still defines,
  -- and advice on those re-attaches (a field not recreated takes its advice).
  for key in pairs(saved.fields) do
    remuda[key], field_owners[key] = nil, nil
  end
  for index = 1, advice_count do
    local advice = declared_advice[index]
    with_owner(name, remuda.advise, advice.path, advice.how, function(...)
      return with_owner(name, advice.run, state, ...)
    end, { id = advice.id, depth = advice.depth })
  end
end

local function unregister_tools(name, previous)
  for _, old_name in ipairs(previous and previous.tools or {}) do
    if module_tool_owners[old_name] == name then
      remuda.tools[old_name] = nil
      remuda._registry[old_name] = nil
      module_tool_owners[old_name] = nil
    end
  end
end

local function install_hooks(name, group, hooks, hook_count, state)
  for index = 1, hook_count do
    local hook = hooks[index]
    add_hook(hook.event, { fn = function(...)
      return with_owner(name, hook.run, state, ...)
    end, group = group, id = hook.id, depth = type(hook.depth) == "number" and hook.depth or 0,
      src = source_of(hook.run), errors = 0 })
  end
end

local function install_tools(name, tools, prepared_tools, state)
  for index, word in ipairs(prepared_tools) do
    local declared = tools[index]
    word.run = function(arguments, caller)
      return with_owner(name, declared.run, state, arguments, caller)
    end
    remuda.tools[word.name] = word
    module_tool_owners[word.name] = name
    register(word.name, word.about, word.name .. "(" .. arg_list(word.args, word.needs) .. ") -> string")
  end
end

local function install_contributions(name, contributes, state)
  local declared_contributions = {}
  for point, entries in pairs(contributes) do
    contributions[point] = contributions[point] or {}
    for _, entry in ipairs(entries) do
      local bound = {}
      for key, field in pairs(entry) do
        bound[key] = type(field) == "function" and function(...) return field(state, ...) end or field
      end
      local contribution = { owner = name, entry = bound }
      contributions[point][entry.id] = contribution
      declared_contributions[#declared_contributions + 1] = contribution
    end
  end
  return declared_contributions
end

local function install_schedules(name, schedules, schedule_count, state)
  local schedule_handles = {}
  for index = 1, schedule_count do
    local declared = schedules[index]
    schedule_handles[index] = with_owner(name, remuda.schedule, {
      name = declared.name,
      every = declared.every,
      after = declared.after,
      run = function() return with_owner(name, declared.run, state) end,
    })
  end
  return schedule_handles
end

local function new_activation(name, candidate, state, version, timeout_ms, tool_names, schedule_handles, declared_contributions)
  local stop = candidate.stop and function(stopped_state)
    return with_owner(name, candidate.stop, stopped_state)
  end
  local activation
  local start = candidate.start and function(started_state)
    activation.start_attempted = true
    local result = with_owner(name, candidate.start, started_state)
    activation.started = true
    return result
  end
  local commands = candidate.commands and function(command_state)
    return with_owner(name, candidate.commands, command_state)
  end
  local ready = candidate.ready and function(ready_state)
    return with_owner(name, candidate.ready, ready_state)
  end
  activation = {
    version = version,
    state = state,
    tools = tool_names,
    schedules = schedule_handles,
    advice = {},
    contributions = declared_contributions,
    stop = stop,
    start = start,
    commands = commands,
    resume = candidate.resume and function(module_state) return with_owner(name, candidate.resume, module_state) end,
    started = false,
    start_attempted = false,
    source_refresh_ready = candidate.source_refresh_ready and function(module_state) return with_owner(name, candidate.source_refresh_ready, module_state) end,
    daemon_reload_ready = candidate.daemon_reload_ready and function(module_state) return with_owner(name, candidate.daemon_reload_ready, module_state) end,
    ready = ready,
    timeout_ms = timeout_ms,
    stopped = false,
  }
  return activation
end

local function record_advice(name, activation, declared_advice, advice_count)
  for index = 1, advice_count do
    local declared = declared_advice[index]
    local entry = advised[declared.path]
    for _, advice in ipairs(entry and entry.list or {}) do
      if advice.owner == name and advice.id == declared.id then
        activation.advice[#activation.advice + 1] = advice
        break
      end
    end
  end
end

local function restore_hooks(saved_hooks, owned)
  for event, registered in pairs(remuda.hooks) do
    local restored = saved_hooks[event] or {}
    local known = {}
    for _, hook in ipairs(restored) do known[hook] = true end
    for _, hook in ipairs(registered) do
      if not owned(hook) and not known[hook] then
        restored[#restored + 1] = hook
      end
    end
    -- Survivors were appended; put them back by depth. table.sort is not
    -- stable, so ties fall back to their position.
    local position = {}
    for index, hook in ipairs(restored) do position[hook] = index end
    table.sort(restored, function(a, b)
      local left, right = a.depth or 0, b.depth or 0
      if left ~= right then return left < right end
      return position[a] < position[b]
    end)
    remuda.hooks[event] = restored
  end
end

local function restore_tools(saved_tools)
  for tool_name, saved in pairs(saved_tools) do
    remuda.tools[tool_name], remuda._registry[tool_name], module_tool_owners[tool_name] =
      saved[1], saved[2], saved[3]
  end
end

local function restore_schedules(name, schedule_handles, saved)
  for _, handle in ipairs(schedule_handles) do
    remuda.cancel(handle)
  end
  -- A failing start can register schedules imperatively. They have the
  -- module owner but are absent from the declaration's schedule_handles.
  -- Preserve schedules that existed before activation; the previous
  -- activation's restart path will rebuild its own imperative schedules.
  remove_schedules(name, saved.owned_schedules)
  for handle, schedule in pairs(saved.schedules) do
    remuda.schedules[handle] = schedule
  end
end

local function restore_bindings(name, saved)
  remove_commands(name)
  for command, handler in pairs(saved.commands) do
    remuda._extension_commands[command], extension_command_owners[command] = handler, name
  end
  remove_fields(name)
  for key, value in pairs(saved.fields) do
    remuda[key], field_owners[key] = value, name
  end
  if keymaps then keymaps.restore(name, saved.keys) end
  restore_advice(saved.advice)
end

local function restore_contributions(name, saved_contributions)
  for point, items in pairs(contributions) do
    local restored = saved_contributions[point] or {}
    for id, item in pairs(items) do
      if item.owner ~= name and restored[id] == nil then restored[id] = item end
    end
    contributions[point] = restored
  end
end

local function discard_failed_restart(name, previous, owned)
  remove_hooks(owned)
  unregister_tools(name, previous)
  for _, handle in ipairs(previous.schedules) do remuda.cancel(handle) end
  remove_commands(name)
  remove_fields(name)
  if keymaps then keymaps.drop(name) end
  drop_owned_advice(name)
  remove_contributions(name, {})
  modules[name] = nil
end

local function restart_module(name, previous, owned)
  -- Memoized starts cannot rebuild registrations after they have been cleared.
  -- A resume callback reopens stopped resources against the restored snapshot;
  -- it must not register the same hooks/schedules again or reread changed code.
  local restart = previous and (previous.resume or (previous.stopped and previous.start))
  if restart then
    if not previous.resume then clear_imperative_module_registrations(name, previous) end
    local was_active = remuda._lifecycle_start_active
    remuda._lifecycle_start_active = true
    local ok, err = pcall(restart, previous.state)
    remuda._lifecycle_start_active = was_active
    if ok then
      previous.stopped = false
    else
      io.stderr:write("remuda module restart error for " .. name .. ": " .. tostring(err) .. "\n")
      discard_failed_restart(name, previous, owned)
    end
  end
end

local function rollback_activation(name, activation, previous, saved, owned)
  stop_module_activation(name, activation)
  cancel_owner_timers(name)
  restore_hooks(saved.hooks, owned)
  restore_tools(saved.tools)
  restore_schedules(name, activation.schedules, saved)
  restore_bindings(name, saved)
  restore_contributions(name, saved.contributions)
  modules[name] = previous
  restart_module(name, previous, owned)
end

local function activate_candidate(name, candidate, commands_only)
  local version = module_version(candidate)
  validate_callbacks(candidate, {"start", "commands", "stop", "resume", "ready"})
  local timeout_ms = ready_timeout(candidate)
  local hooks, hook_count = prepare_hooks(candidate)
  local tools, prepared_tools, tool_names = prepare_tools(name, candidate)
  local schedules, schedule_count = prepare_schedules(candidate)
  local declared_advice, advice_count = prepare_advice(candidate)
  local contributes = prepare_contributions(name, candidate)
  local migrations = module_migrations(candidate, version)
  validate_callbacks(candidate, {"source_refresh_ready", "daemon_reload_ready"})
  local previous = modules[name]
  local state = module_state_for(name, candidate, previous, migrations, version)

  -- Stop the previous activation while it still owns its registrations and
  -- before the replacement's start can run. A cleanup error is diagnostic,
  -- not a reason to prevent reload.
  stop_module_activation(name, previous)
  cancel_owner_timers(name)

  -- Snapshot what this activation replaces, so a failing `start` can put the
  -- previous activation back (#129). State mutated by that `start` stays.
  local saved = snapshot_registrations(name, tool_names, previous)

  -- Everything the mod owns goes: its reserved group (declared hooks) and
  -- whatever it registered imperatively in its own extent.
  local group = "remuda-module:" .. name
  local function owned(hook) return hook.group == group or hook.owner == name end
  replace_advice(name, saved, declared_advice, advice_count, state)
  remove_hooks(owned)
  unregister_tools(name, previous)
  install_hooks(name, group, hooks, hook_count, state)
  install_tools(name, tools, prepared_tools, state)
  for _, handle in ipairs(previous and previous.schedules or {}) do
    remuda.cancel(handle)
  end
  remove_contributions(name, {})
  local declared_contributions = install_contributions(name, contributes, state)
  local schedule_handles = install_schedules(name, schedules, schedule_count, state)
  local activation = new_activation(name, candidate, state, version, timeout_ms,
    tool_names, schedule_handles, declared_contributions)
  record_advice(name, activation, declared_advice, advice_count)
  modules[name] = activation

  local function rollback()
    rollback_activation(name, activation, previous, saved, owned)
  end
  local start, commands = activation.start, activation.commands
  activation.rollback = rollback
  local launch_start = start
  if commands_only and commands and not (previous and previous.started) then launch_start = nil end
  return true, state, launch_start, rollback, commands
end

-- REACTIVATE false is `exec`: ensure the mod is active and launch a
-- commands-only activation once; leave a started mod alone. Only `reload`
-- replaces an activation and re-runs its hooks (#116).
-- A `start` that failed rolls back (#129), so the next `exec` retries it.
function remuda._activate_module(name, candidate, reactivate, commands_only)
  if type(name) ~= "string" or name == "" then
    error("module name must be a non-empty string", 0)
  end
  if reactivate == false and modules[name] ~= nil then
    local active = modules[name]
    if not commands_only and not active.started and active.start then
      return false, active.state, active.start, active.rollback, nil
    end
    return false
  end
  return activate_candidate(name, candidate, commands_only)
end

-- Called by the daemon's clean shutdown path. A snapshot avoids mutation
-- hazards if a stop callback activates another module.
function remuda._stop_modules()
  local active = {}
  for name, module in pairs(modules) do active[#active + 1] = { name, module } end
  for _, pair in ipairs(active) do
    local name, module = pair[1], pair[2]
    stop_module_activation(name, module)
    cancel_owner_timers(name)
  end
end

-- `remuda reload` asks every active mod before it hands the daemon over.
-- daemon_reload_ready(state) returns nil when a reload is fine now, or a
-- reason; a mod without it never blocks. One line per mod that says no.
function remuda._daemon_reload_check()
  local names = {}
  for name, module in pairs(modules) do
    if module.daemon_reload_ready and not module.stopped then
      names[#names + 1] = name
    end
  end
  table.sort(names)
  local busy = {}
  for _, name in ipairs(names) do
    local module = modules[name]
    local ok, reason = pcall(module.daemon_reload_ready, module.state)
    if not ok then
      busy[#busy + 1] = "mod " .. name .. ": daemon_reload_ready failed: " .. tostring(reason)
    elseif reason ~= nil then
      busy[#busy + 1] = "mod " .. name .. ": " .. tostring(reason)
    end
  end
  return table.concat(busy, "\n")
end
register("_daemon_reload_check", "Internal: why active mods say a daemon reload must wait, one line each.", "_daemon_reload_check() -> string")

-- The CLI polls this small lifecycle result between Eval requests. Keep the
-- readiness callback in the declaration table, not as another public remuda
-- word; an absent callback preserves today's immediate exec completion.
function remuda._module_readiness(name)
  local module = modules[name]
  if not module or not module.ready then return { status = "ready" } end
  local ok, ready, message = pcall(module.ready, module.state)
  if not ok then return { status = "failed", message = tostring(ready) } end
  if ready == true and message == nil then return { status = "ready" } end
  if ready == nil and message == nil then
    return { status = "pending", timeout_ms = module.timeout_ms }
  end
  if ready == nil and type(message) == "string" then
    return { status = "failed", message = message }
  end
  return {
    status = "failed",
    message = "ready must return true, nil, or nil, message",
  }
end
register("_module_readiness", "Internal readiness poll for remuda exec.", "_module_readiness(name) -> {status, timeout_ms?, message?}")

local escapes = {
  ['"'] = '\\"',
  ["\\"] = "\\\\",
  ["\n"] = "\\n",
  ["\r"] = "\\r",
  ["\t"] = "\\t",
}

-- One JSON string. Non-ASCII bytes travel as they are: a Lua string is bytes,
-- the transport is UTF-8, and re-encoding them would only invent a second bug.
local function quoted(text)
  local escaped = tostring(text):gsub('[%c"\\]', function(c)
    return escapes[c] or string.format("\\u%04X", c:byte())
  end)
  return '"' .. escaped .. '"'
end

local function sorted_keys(table_value)
  local keys = {}
  for key in pairs(table_value) do
    keys[#keys + 1] = key
  end
  -- Lua's hash order differs between runs, and `tools/list` is something a
  -- person diffs. Sorted, so the same registry always renders the same list.
  table.sort(keys)
  return keys
end

-- buffer and window: named text an extension can create and show, and a
-- screen rectangle to show it in — Emacs's own split. Pure Lua state, the
-- same shape as `remuda.tools`/`remuda.schedules` above: it does not survive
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
  if type(name) ~= "string" or name == "" then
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
  if type(name) ~= "string" or name == "" then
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

-- What `tools/list` adds to the frame's own five, as MCP descriptor JSON.
-- Rust asks for this by name; keep the shape or `mcp.rs` will not parse it.
function remuda._descriptors()
  local out = {}
  for _, name in ipairs(sorted_keys(remuda.tools)) do
    local word = remuda.tools[name]
    local properties = {}
    for _, key in ipairs(sorted_keys(word.args)) do
      properties[#properties + 1] = quoted(key)
        .. ':{"type":"string","description":'
        .. quoted(word.args[key])
        .. "}"
    end
    local required = {}
    for _, key in ipairs(word.needs) do
      required[#required + 1] = quoted(key)
    end
    out[#out + 1] = '{"name":'
      .. quoted(name)
      .. ',"description":'
      .. quoted(word.about)
      .. ',"inputSchema":{"type":"object","properties":{'
      .. table.concat(properties, ",")
      .. '},"required":['
      .. table.concat(required, ",")
      .. "]}}"
  end
  return "[" .. table.concat(out, ",") .. "]"
end
register(
  "_descriptors",
  "MCP tool descriptors for everything `remuda.tool` has registered.",
  "_descriptors() -> string"
)

-- One `tools/call`. A missing tool and a missing argument both raise, because
-- the daemon turns a raise into `isError: true` and a return into success — and
-- a model reads a successful empty answer as an answer.
local function tool_for_call(name, arguments)
  local word = remuda.tools[name]
  if not word then
    error("no such tool: " .. tostring(name), 0)
  end
  arguments = arguments or {}
  for _, key in ipairs(word.needs) do
    if arguments[key] == nil then
      error(name .. " needs `" .. key .. "`", 0)
    end
  end
  return word, arguments
end

function remuda._call(name, arguments, caller)
  local word
  word, arguments = tool_for_call(name, arguments)
  -- Preserve only the bridge capability. Native identity is captured before
  -- extensions load and always replaces any supplied caller fields.
  local context = native_caller()
  if context.kind == "session" then
    native_caller_live(context.session, context.instance_id)
  end
  local caller_data = {
    capability = type(caller) == "table" and caller.capability or nil,
    kind = context.kind,
    session = context.session,
    instance_id = context.instance_id,
  }
  local answer = word(arguments, caller_data)
  if answer == nil then
    return ""
  end
  if type(answer) == "table" and rawget(answer, "__remuda_pending_handle") ~= nil then
    return answer
  end
  return tostring(answer)
end
register("_caller_live", "Check that the captured caller session name and instance_id still identify the same live registered launch. Missing, changed, exited, or unreadable sessions raise an error.", "_caller_live(session, instance_id) -> true")
register("_call", "Dispatch one MCP tools/call by name. Always supplies a fresh caller table; only the incoming capability is retained. A captured session caller is revalidated immediately before dispatch.", "_call(name, arguments, caller) -> string")

-- Input is expressed as two words: one contiguous text burst, then a
-- separately-timed submit key after the composer shows the text.
remuda.input = {}

local input_line_prompt_glyphs = { "❯", ">", "›" }
local input_line_codex_placeholder = "Ask Codex to do anything"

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
  if type(cursor.row) ~= "number" or cursor.row % 1 ~= 0
      or cursor.row < 1 or cursor.row > #screen.rows then
    return nil, "session cursor row is outside the captured screen"
  end
  return cursor
end

local function is_framed_input(kind, lines, cursor)
  local has_claude_frame = kind == "claude"
  -- In generic mode, a stray vertical box character elsewhere on screen is
  -- not enough to classify the cursor row as a Claude composer frame.
  if kind == nil then
    local cursor_raw = lines[cursor.row]
    if cursor_raw:sub(1, 3) == "│" then
      local after_frame = cursor_raw:sub(4):gsub("^ +", "")
      for _, glyph in ipairs(input_line_prompt_glyphs) do
        if after_frame:sub(1, #glyph) == glyph then has_claude_frame = true; break end
      end
    end
  end
  return has_claude_frame
end

local function prompt_text(raw_cursor_line, cursor, has_claude_frame)
  local is_framed_prompt = has_claude_frame and raw_cursor_line:sub(1, 3) == "│"
  local prompt_line = raw_cursor_line
  if is_framed_prompt then prompt_line = prompt_line:sub(4) end
  local cursor_line = prompt_line:gsub("^ +", "")
  local prompt_glyph, text
  for _, glyph in ipairs(input_line_prompt_glyphs) do
    if cursor_line:sub(1, #glyph) == glyph then
      prompt_glyph, text = glyph, cursor_line:sub(#glyph + 1)
      break
    end
  end
  if not prompt_glyph then return nil, "cursor row has no supported prompt glyph" end
  local leading_spaces = prompt_line:match("^( *)")
  local prefix = #leading_spaces + (is_framed_prompt and 1 or 0) + 1
  if cursor.col ~= prefix + 1 and cursor.col ~= prefix + 2 then
    return nil, "cursor column is not immediately after the prompt glyph"
  end
  return input_line_trim(text:gsub("│%s*$", ""))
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
  local lines = {}
  for index, row in ipairs(screen.rows) do
    -- Butler's notify policy discards dim spans on the cursor row before
    -- checking it: dim ghost suggestions are not unsent user input.
    lines[index] = input_line_row_text(row, index == cursor.row):gsub("\194\160", " ")
  end
  local has_claude_frame = is_framed_input(kind, lines, cursor)
  if cursor.row > 1 and has_draft_above(lines[cursor.row - 1], has_claude_frame) then
    return nil, "non-blank rows appear above the cursor prompt"
  end
  local text, failure = prompt_text(lines[cursor.row], cursor, has_claude_frame)
  if not text then return nil, failure end
  if (kind == "codex" or kind == nil) and text == input_line_codex_placeholder then
    return true
  end
  if text ~= "" then return nil, "cursor prompt contains visible text" end

  -- Rows below the cursor are footer area (`? for shortcuts` applies to all
  -- kinds); they never change the cursor-row allow-list result.
  return true
end

local function valid_input_kind(kind)
  return kind == nil or kind == "shell" or kind == "claude" or kind == "codex"
end

function remuda.input_line_empty(session, opts)
  if type(session) ~= "string" or session == "" then
    return nil, "session must be a non-empty name"
  end
  if opts ~= nil and type(opts) ~= "table" then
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
local activity_state = {working = "working", idle = "idle", ["needs you"] = "blocked"}

local function status_cell(session, decoration)
  if not session.alive then return "\27[31m●\27[0m " end
  local status = session.program_status
  local fresh = session.program_status_fresh == true and type(status) == "table"
  local activity = type(decoration) == "table" and decoration.activity
  return (fresh and status_icons[status.state])
    or status_icons[activity_state[activity]]
    or "\27[32m●\27[0m "
end

local function validate_snapshot_size(sessions)
  local count, length = 0, #sessions
  assert(length <= 256, "session snapshot too large")
  for key in pairs(sessions) do
    assert(type(key) == "number" and key % 1 == 0 and key >= 1 and key <= length, "invalid session snapshot key")
    count = count + 1
  end
  assert(count == length, "sparse session snapshot")
end

local function validate_snapshot_id(id)
  assert(type(id) == "string" and id ~= "" and #id <= 256
    and not id:find("[%z\1-\31\127]"), "unbound session instance")
end

local function snapshot_entries(sessions, strict)
  assert(type(sessions) == "table", "invalid session snapshot")
  if strict then validate_snapshot_size(sessions) end
  local ordered, seen, frameable = {}, {}, true
  for _, session in ipairs(sessions) do
    assert(type(session) == "table" and type(session.name) == "string", "invalid session name")
    if strict then
      assert(session.name ~= "" and #session.name <= 256 and not session.name:find("[%z\1-\31\127]"), "invalid session name")
    elseif session.name:find("[\t\r\n]") then
      frameable = false
    end
    assert(not seen[session.name], "duplicate session name")
    local id = session.instance_id
    if strict then validate_snapshot_id(id) end
    seen[session.name] = { name = session.name, instance_id = id, snapshot = session_copy(session), depth = 0 }
    ordered[#ordered + 1] = seen[session.name]
  end
  return ordered, seen, frameable
end

local function ordered_entries(requested, ordered, seen)
  local chosen, result = {}, {}
  for _, item in ipairs(requested) do
    local name = type(item) == "table" and item.name
    local entry = type(name) == "string" and seen[name]
    if entry and not chosen[name] then
      local depth = tonumber(item.depth) or 0
      if depth ~= depth then depth = 0 end
      entry.depth = math.max(0, math.min(20, math.floor(depth)))
      result[#result + 1], chosen[name] = entry, true
    end
  end
  for _, entry in ipairs(ordered) do
    if not chosen[entry.name] then result[#result + 1] = entry end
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
  if type(value) ~= "string" then return nil end
  value = value:gsub("[%z\1-\31\127]", " ")
  if not utf8.len(value) then return nil end
  if #value > limit then
    value = value:sub(1, limit)
    while #value > 0 and not utf8.len(value) do value = value:sub(1, -2) end
  end
  return value ~= "" and value or nil
end

local function decoration_fields(decoration, fields)
  -- A decorator that reports only an activity still counts as decorated: its
  -- word is no longer drawn, but the legacy detail hook must not fill the
  -- gap with text the owner asked the list to stop showing.
  local decorated = false
  if decoration then
    local activity = decoration.activity
    if activity == "working" or activity == "idle" or activity == "other" or activity == "needs you" then decorated = true end
    local kind = safe_text(decoration.agent_kind, 32)
    local description = safe_text(decoration.description, 160)
    if kind then fields[#fields + 1] = kind; decorated = true end
    if description then fields[#fields + 1] = description; decorated = true end
  end
  return decorated
end

local function session_decoration(entry)
  local decoration
  if type(remuda.session_list_decorate) == "function" then
    local ok, value = pcall(remuda.session_list_decorate, session_copy(entry.snapshot))
    if ok and type(value) == "table" then decoration = value end
  end
  return decoration
end

local function decorate_session(entry)
  local decoration = session_decoration(entry)
  local fields = {}
  local decorated = decoration_fields(decoration, fields)
  if not decorated and type(remuda.session_detail) == "function" then
    local ok, value = pcall(remuda.session_detail, session_copy(entry.snapshot))
    if ok then local detail = safe_text(value, 256); if detail then fields[#fields + 1] = detail end end
  end
  entry.detail = #fields > 0 and table.concat(fields, " · ") or nil
  entry.status = status_cell(entry.snapshot, decoration)
  return decoration and decoration.layout == "compact"
end

local function selected_session(entry, index, selected_name, selected_id, selected_index)
  return selected_name ~= nil and entry.name == selected_name and (selected_id == nil or entry.instance_id == selected_id)
    or selected_name == nil and selected_index ~= nil and index - 1 == selected_index
end

local function session_lines(entry, selected, compact)
  local detail = entry.detail
  local name_style = selected and "\27[1;7;36m" or "\27[1m"
  local reset = "\27[0m"
  local first = entry.status .. " " .. name_style .. entry.name .. reset
  local second = detail and ("\27[2m" .. detail .. reset) or ""
  local lines
  if compact then
    lines = { detail and first .. "  " .. second or first }
  else
    lines = { first, second, "" }
  end
  local pad = string.rep(" ", 2 * entry.depth)
  for i, line in ipairs(lines) do lines[i] = pad .. line end
  return lines
end

local function render_session_snapshot(sessions, _, selected_name, selected_id, strict, selected_index)
  local entries, seen, frameable = snapshot_entries(sessions, strict)
  local ordered, has_order = session_order(entries, seen, frameable)
  local compact = false
  for _, entry in ipairs(ordered) do
    if decorate_session(entry) then compact = true end
  end
  local rows = {}
  for index, entry in ipairs(ordered) do
    local selected = selected_session(entry, index, selected_name, selected_id, selected_index)
    rows[index] = {
      name = entry.name, instance_id = entry.instance_id,
      lines = session_lines(entry, selected, compact),
    }
  end
  return { height = compact and 1 or 3, entries = rows, has_order = has_order }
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

-- Render the live registry for the manual command. The registry is the source
-- of truth for every host-bound and Lua-defined word; format changes only affect
-- presentation.
local function registry_rows()
  local rows = {}
  for _, name in ipairs(sorted_keys(remuda._registry)) do
    if name:sub(1, 1) ~= "_" then
      local word = remuda._registry[name]
      rows[#rows + 1] = {
        name = word.name,
        signature = word.signature,
        description = word.about,
        kind = word.signature == "table" and "variable" or "function",
      }
    end
  end
  return rows
end

local function registry_json(rows)
  local functions, variables = {}, {}
  for _, row in ipairs(rows) do
    local encoded = '{"name":' .. quoted(row.name)
      .. ',"signature":' .. quoted(row.signature)
      .. ',"description":' .. quoted(row.description) .. '}'
    if row.kind == "variable" then
      variables[#variables + 1] = encoded
    else
      functions[#functions + 1] = encoded
    end
  end
  return '{"name":"remuda","runtime":{"functions":['
    .. table.concat(functions, ",")
    .. '],"classes":[],"variables":['
    .. table.concat(variables, ",") .. ']}}'
end

local function registry_markdown(rows)
  local lines = {"# Remuda Lua runtime", ""}
  for _, row in ipairs(rows) do
    lines[#lines + 1] = "## `" .. row.name .. "`"
    lines[#lines + 1] = ""
    lines[#lines + 1] = "`" .. row.signature .. "` — " .. row.description
    lines[#lines + 1] = ""
  end
  return table.concat(lines, "\n")
end

local function registry_rst(rows)
  local lines = {"Remuda Lua runtime", "==================", ""}
  for _, row in ipairs(rows) do
    lines[#lines + 1] = row.name
    lines[#lines + 1] = string.rep("-", #row.name)
    lines[#lines + 1] = ""
    -- A bare |word| is an RST substitution reference; escape description pipes
    -- so a list like around|before|after renders as text, not a missing link.
    local description = row.description:gsub("|", "\\|")
    lines[#lines + 1] = "``" .. row.signature .. "`` — " .. description
    lines[#lines + 1] = ""
  end
  return table.concat(lines, "\n")
end

function remuda._registry_dump(format)
  local rows = registry_rows()
  if format == "json" then return registry_json(rows) end
  if format == "markdown" then return registry_markdown(rows) end
  if format == nil or format == "rst" then return registry_rst(rows) end
  error("unknown documentation format: " .. tostring(format), 0)
end
register("_registry_dump", "Render the live word registry as documentation.", "_registry_dump(format?) -> string")

-- Boot/upgrade gate: new Lua checks this before sending a v2 spec, because an
-- old core silently ignores unknown spec fields. Pure: raw reads only (no
-- metamethods), no I/O, and the text never echoes caller strings beyond the
-- reviewed public feature names below.
-- The only caller strings ever echoed. Reviewed list: adding a public feature
-- to cli_parse.rs FEATURES is a conscious edit here too.
local public_features = { stable_report = true, strict_v2 = true, repeat_policy = true,
  option_required = true, custom_usage = true }
local function cap_list_has(caps, key, want)
  local list = rawget(caps, key)
  if type(list) ~= "table" then return false end
  for i = 1, math.min(rawlen(list), 1024) do
    if rawequal(rawget(list, i), want) then return true end
  end
  return false
end
local function cap_int(need, key)
  local v = rawget(need, key)
  if v == nil then return nil, true end
  if math.type(v) ~= "integer" then return nil, false end
  return v, true
end
-- Unit-test images load this file without the native cli binding.
if remuda.cli then
  local function feature_count(features)
    -- Fail closed: a dense array of at most 1024 strings, no other keys.
    local n, keys = rawlen(features), 0
    if n > 1024 then return nil end
    for i = 1, n do
      if type(rawget(features, i)) ~= "string" then return nil end
    end
    for _ in next, features do
      keys = keys + 1
      if keys > n then return nil end
    end
    return n
  end

  local function current_capabilities()
    local cli = rawget(remuda, "cli")
    local getter = type(cli) == "table" and rawget(cli, "capabilities") or nil
    local called, caps = false, nil
    if type(getter) == "function" then called, caps = pcall(getter) end
    if called and type(caps) == "table" then return caps end
  end

  local function missing_capabilities(caps, spec_v, report_v, features, n)
    local missing = {}
    if spec_v and not cap_list_has(caps, "spec_versions", spec_v) then
      missing[#missing + 1] = "spec_version " .. spec_v
    end
    if report_v and not cap_list_has(caps, "report_versions", report_v) then
      missing[#missing + 1] = "report_version " .. report_v
    end
    for i = 1, n do
      local name = rawget(features, i)
      if not cap_list_has(caps, "features", name) then
        missing[#missing + 1] = public_features[name] and name or "<feature>"
      end
    end
    return missing
  end

  function remuda.cli.require(need)
    local next_line = "\nNext: remuda upgrade"
    local bad = "remuda: invalid requirement.\nNext: remuda doc"
    if type(need) ~= "table" then return false, bad end
    local spec_v, ok1 = cap_int(need, "spec_version")
    local report_v, ok2 = cap_int(need, "report_version")
    local features = rawget(need, "features")
    if not (ok1 and ok2) or (features ~= nil and type(features) ~= "table") then return false, bad end
    features = features or {}
    local n = feature_count(features)
    if not n then return false, bad end
    local caps = current_capabilities()
    if not caps then
      return false, "remuda: this core predates CLI capabilities; upgrade it." .. next_line
    end
    local missing = missing_capabilities(caps, spec_v, report_v, features, n)
    if #missing == 0 then return true end
    return false, "remuda: this core is too old: missing " .. table.concat(missing, ", ") .. "." .. next_line
  end
  register("cli.require", "Check remuda.cli.capabilities() before sending a v2 spec: need = {features?, spec_version?, report_version?}. Returns true, or false and a diagnostic ending in 'Next: remuda upgrade'; a core without capabilities counts as old.", "cli.require(need) -> true | false, text")
end

-- The first word, and the one `docs/steps/008` found missing: readiness. Driving an
-- agent means waiting for it, and every caller so far has written this loop
-- again — `tests/api/v1.lua` has its own copy.
remuda.tool({
  name = "wait_for",
  about = "Wait until a session's screen matches a Lua pattern, then answer with "
    .. "that screen. Fails when the deadline passes instead of answering with a "
    .. "screen that does not match. Use it after `send` rather than guessing a delay.",
  args = {
    session = "The session to watch.",
    pattern = "A Lua pattern the screen must match. `%$ %s*$` is a shell prompt.",
    seconds = "How long to wait before giving up. Default 30; positive and at most 300.",
  },
  needs = { "session", "pattern" },
  run = function(a)
    -- MCP argument values arrive as strings; every schema this frame emits says
    -- so. A number is what this one means, and `tonumber` is where that is said.
    local seconds = tonumber(a.seconds) or 30
    if seconds ~= seconds or seconds <= 0 or seconds > 300 then
      error("wait_for seconds must be positive and no greater than 300", 0)
    end
    local deadline = remuda.clock() + seconds * 1000
    local screen = remuda.capture(a.session)
    if branch_matches({ match = a.pattern }, screen) then
      return screen
    end

    local timer
    local pending = new_pending_handle(seconds + 1, function()
      if timer then timer:cancel() end
    end)
    local function reject_deadline()
      pending:reject(string.format(
        "%s never matched %q within %gs. last screen:\n%s",
        a.session,
        a.pattern,
        seconds,
        screen or ""
      ))
    end
    local poll
    poll = function()
      timer = nil
      local ok, latest = pcall(remuda.capture, a.session)
      if not ok then
        pending:reject(tostring(latest))
        return
      end
      screen = latest
      if branch_matches({ match = a.pattern }, screen) then
        pending:resolve(0, screen, "")
        return
      end
      local remaining = (deadline - remuda.clock()) / 1000
      if remaining <= 0 then
        reject_deadline()
        return
      end
      timer = remuda.after(math.max(0.01, math.min(0.1, remaining)), poll)
    end
    timer = remuda.after(math.max(0.01, math.min(0.1, seconds)), poll)
    return pending
  end,
})

-- request_counts/schedule_skips (docs/steps/033's follow-up) were readable from
-- Lua but not MCP: remuda._call only reaches remuda.tools, a separate
-- registry from the top-level remuda table these two already live on.
-- Registering them here is the fix — the same remuda.tool every other MCP
-- tool already uses, not a new mechanism.
remuda.tool({
  name = "request_counts",
  about = "The daemon's own request-dispatch counts (list/eval/capture_styled), "
    .. "counted at the one place every round trip crosses. Use it to measure "
    .. "how many round trips a real operation actually costs.",
  run = function()
    local c = remuda.request_counts()
    return "list=" .. c.list .. ",eval=" .. c.eval .. ",capture_styled=" .. c.capture_styled
  end,
})

remuda.tool({
  name = "schedule_skips",
  about = "How many periodic-schedule ticks the daemon has skipped because "
    .. "the previous tick's callback was still running, and how many of "
    .. "those skips are still consecutive right now.",
  run = function()
    local c = remuda.schedule_skips()
    return "consecutive=" .. c.consecutive .. ",total=" .. c.total
  end,
})

local function validate_process(spec, label)
  if type(spec) ~= "table" then error(label .. " needs a spec table", 3) end
  if type(spec.argv) ~= "table" or #spec.argv == 0 then
    error(label .. " needs a non-empty `argv`", 3)
  end
  for i, arg in ipairs(spec.argv) do
    if type(arg) ~= "string" or (i == 1 and arg == "") then
      error(label .. " argv must contain strings and a non-empty executable", 3)
    end
  end
end

local function invalid_cwd(spec)
  return spec.cwd ~= nil and (type(spec.cwd) ~= "string" or not utf8.len(spec.cwd))
end

local function process_start(spec)
  validate_process(spec, "a process")
  if spec.on_line ~= nil and (type(spec.on_line) ~= "string" or spec.on_line == "") then
    error("a process's `on_line`, when given, must be a non-empty string", 2)
  end
  if spec.on_exit ~= nil and (type(spec.on_exit) ~= "string" or spec.on_exit == "") then
    error("a process's `on_exit`, when given, must be a non-empty string", 2)
  end
  if invalid_cwd(spec) then
    error("process cwd must be an absolute path to an existing directory. Next: pass the directory's full path.", 2)
  end
  local id, refused = remuda._process_spawn(
    spec.argv, spec.on_line, spec.on_exit, spec.cwd, spec.env, spec.clear_env
  )
  if id == nil then error(refused, 2) end
  return id
end

local function process_timeout(spec)
  local timeout = spec.timeout
  if timeout == nil then timeout = 5 end
  if type(timeout) ~= "number" or timeout ~= timeout or timeout <= 0 or timeout > 30 then
    error("process.run timeout must be positive and at most 30 seconds", 3)
  end
  return timeout
end

local function process_hold_lines(spec)
  local stdin_hold_until_lines = spec.stdin_hold_until_lines
  if stdin_hold_until_lines ~= nil and (type(stdin_hold_until_lines) ~= "number"
      or stdin_hold_until_lines ~= stdin_hold_until_lines
      or stdin_hold_until_lines % 1 ~= 0
      or stdin_hold_until_lines < 1 or stdin_hold_until_lines > 1000) then
    error("process.run stdin_hold_until_lines must be an integer from 1 through 1000. Next: pass a whole number in that range.", 3)
  end
  return stdin_hold_until_lines
end

local function process_run(spec)
  validate_process(spec, "process.run")
  if spec.stdin ~= nil and type(spec.stdin) ~= "string" then
    error("process.run stdin must be a string", 2)
  end
  local timeout = process_timeout(spec)
  local stdin_hold_until_lines = process_hold_lines(spec)
  if invalid_cwd(spec) then
    error("process.run cwd must be an absolute path to an existing directory. Next: pass the directory's full path.", 2)
  end
  local result, refused = remuda._process_run(
    spec.argv, spec.stdin, timeout, spec.cwd, stdin_hold_until_lines, spec.env, spec.clear_env
  )
  if result == nil then error(refused, 2) end
  return result
end
remuda.process = setmetatable({ run = process_run }, {
  __call = function(_, spec) return process_start(spec) end,
})
register("process", "Spawn an asynchronous plain-pipe child; process.run executes argv synchronously with bounded timeout and output. `env`, when given, sets string variables on top of the daemon's environment. `clear_env=true` starts with an empty environment before applying `env`; callers must pass every variable the child needs, including SystemRoot and PATH on Windows. Names cannot be empty or contain '=' or NUL; names and values must be strings, and values cannot contain NUL. On Windows, environment names are case-insensitive: names differing only by case refer to the same variable, and which value wins is undefined; do not pass both. `cwd`, when given, is an absolute path to an existing directory where the child starts. With `cwd`, a bare argv[1] is searched in the daemon's absolute PATH entries; without `cwd`, lookup uses the child's PATH. With `cwd`, `argv[1]` must be an absolute path or a bare command name, and a bare name is never searched in `cwd`. Use this word, not process.run, for a command that can take longer than 30 seconds.", "process{argv, on_line?, on_exit?, cwd?, env?, clear_env?} -> id; process.run(spec) -> {code, stdout, stderr, timed_out}")
register("process.run", "Run argv directly without a shell; inherits the daemon's environment unless `clear_env=true`, then applies `env` string variables. Callers using a cleared environment must pass every variable the child needs, including SystemRoot and PATH on Windows. Names cannot be empty or contain '=' or NUL; names and values must be strings, and values cannot contain NUL. On Windows, environment names are case-insensitive: names differing only by case refer to the same variable, and which value wins is undefined; do not pass both. Unless `cwd` is given, the child inherits the daemon's working directory. `cwd` is an absolute path to an existing directory where the child starts. With `cwd`, a bare argv[1] is searched in the daemon's absolute PATH entries; without `cwd`, lookup uses the child's PATH. With `cwd`, `argv[1]` must be an absolute path or a bare command name, and a bare name is never searched in `cwd`. Blocks the Lua image until exit or timeout (default 5s, max 30s; longer commands use remuda.process), captures each stream up to 1 MiB. `stdin_hold_until_lines`, when set to an integer from 1 through 1000, keeps stdin open until stdout has that many newlines, the child exits, or timeout. Surviving descendants can keep pipes open; at most 16 background output readers are allowed.", "process.run{argv, stdin?, timeout?, cwd?, stdin_hold_until_lines?, env?, clear_env?} -> {code, stdout, stderr, timed_out, signal?}")

-- Everything defined so far is core's; a mod may not replace it (#145).
for key in pairs(remuda) do core_fields[key] = true end
