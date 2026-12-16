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

-- Private chunks supplied by the host. Only this file chooses installation order.
local bundle = ...
remuda.tools = {}

-- Installed mods may claim a manifest-declared shell command. The core
-- forwards its remaining words here after the mod has been explicitly
-- loaded; it never imports an extension's command parser.
remuda._extension_commands = {}

local function nonempty(value)
  return type(value) == "string" and value ~= ""
end

local function optional_type(value, kind)
  return value == nil or type(value) == kind
end

local function optional_name(value)
  return value == nil or nonempty(value)
end

local function positive_integer(value, limit)
  return type(value) == "number" and value % 1 == 0 and value >= 1 and value <= limit
end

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
  if not nonempty(name) then error("a mod command needs a name", 2) end
  if type(handler) ~= "function" then error("a mod command needs a handler", 2) end
  remuda._extension_commands[name] = handler
  extension_command_owners[name] = current_owner
end
-- The handler's `caller.env` holds forwarded CLI environment values and must
-- not be used for authorization. Capture the native word before user Lua can
-- replace remuda.caller; its result is merged into the handler's caller data.
local native_caller = remuda.caller
local native_caller_live = remuda._caller_live
local function caller_context()
  local context = native_caller()
  if context.kind == "session" then
    native_caller_live(context.session, context.instance_id)
  end
  return context
end

function remuda._dispatch_extension_command(name, args, caller)
  local handler = remuda._extension_commands[name]
  if not handler then
    error("mod command " .. tostring(name) .. " is not loaded; run `remuda " .. tostring(name) .. "` first", 2)
  end
  local context = caller_context()
  local caller_data = caller
  if type(caller_data) ~= "table" then caller_data = {} end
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
  local reason
  if loaded then
    reason = "it did not register the command " .. tostring(name)
  else
    reason = tostring(err):match("^[^\n]*")
  end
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
  local function check_prompt(prompt, method)
    if type(prompt) ~= "table" or type(prompt.label) ~= "string" or type(prompt.callback) ~= "function" then
      error(method .. " needs a label and callback", 3)
    end
  end
  local function remember(handlers, prompt_id, callback)
    handlers[id] = handlers[id] or {}
    handlers[id][prompt_id] = callback
    return prompt_id
  end
  function handle:prompt_secret(prompt)
    check_prompt(prompt, "prompt_secret")
    local prompt_id = native_handle:prompt_secret(prompt.label)
    return remember(pending_secret_handlers, prompt_id, prompt.callback)
  end
  function handle:prompt_line(prompt)
    check_prompt(prompt, "prompt_line")
    for _, key in ipairs({"default", "preface"}) do
      if not optional_type(prompt[key], "string") then
        error("prompt_line " .. key .. " must be a string", 2)
      end
    end
    local prompt_id = native_handle:prompt_line(prompt.label, prompt.default, prompt.preface)
    return remember(pending_line_handlers, prompt_id, prompt.callback)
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
  if not optional_type(on_cancel, "function") then
    error("pending on_cancel must be a function", 2)
  end
  return new_pending_handle(timeout, on_cancel)
end

-- Remove the callback before running user code, which can open a new prompt.
local function take_prompt(handlers, event)
  local callbacks = handlers[event.id]
  if not callbacks then return end
  local callback = callbacks[event.prompt_id]
  callbacks[event.prompt_id] = nil
  if next(callbacks) == nil then handlers[event.id] = nil end
  return callback
end

local function deliver_prompts(handlers, events, field)
  for _, event in ipairs(events) do
    local callback = take_prompt(handlers, event)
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
  if not nonempty(name) then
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
    if not positive_integer(key, #needs) then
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

local function schedule_problem(spec)
  if not optional_name(spec.name) then
    return "a schedule's name, when given, must be a non-empty string"
  end
  if type(spec.every) ~= "number" or spec.every <= 0 then
    return "a schedule needs a positive `every` (seconds)"
  end
  if invalid_delay(spec.after) then
    return "a schedule's `after`, when given, must be a finite non-negative number of seconds"
  end
  if type(spec.run) ~= "function" then
    return "a schedule needs a `run` function"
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
  local problem = schedule_problem(spec)
  if problem then error(problem, 2) end
  local owner = current_owner
  local handle = setmetatable({ name = spec.name }, Schedule)
  -- With no `after`, last_run=0 preserves the daemon-uptime-dependent first
  -- firing. An explicit delay instead anchors the first deadline at creation.
  local last_run = 0
  if spec.after ~= nil then last_run = schedule_clock_now + spec.after - spec.every end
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

local expect = bundle.expect(remuda, register, nonempty)

local function registry_keys(registry, only)
  if only ~= nil then
    if registry[only] ~= nil then return {only} end
    return {}
  end
  local keys = {}
  for key in pairs(registry) do keys[#keys + 1] = key end
  return keys
end

local function sorted_keys(registry, only)
  local keys = registry_keys(registry, only)
  -- Lua's hash order differs between runs, and `tools/list` is something a
  -- person diffs. Sorted, so the same registry always renders the same list.
  table.sort(keys)
  return keys
end

local function due_schedules(schedule_now)
  -- Snapshot the handles, as `emit` does: a run() that schedules must not add
  -- keys mid-`pairs` (undefined in Lua). A cancel mid-tick still takes effect.
  local handles = registry_keys(remuda.schedules)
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

-- Called once per native tick with the current time (seconds, native's
-- clock). Fires every schedule whose own interval has elapsed since ITS OWN
-- last run — native never sees or compares an individual interval itself.
function remuda._take_due_schedules(now)
  deliver_pending_events()
  local schedule_now = now or expect.clock() or schedule_clock_now
  schedule_clock_now = schedule_now
  expect.tick(now)
  return due_schedules(schedule_now)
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

-- Equal depths retain registration order, including after replacement.
local function insert_by_depth(entries, entry)
  local at = #entries + 1
  while at > 1 and (entries[at - 1].depth or 0) > entry.depth do at = at - 1 end
  table.insert(entries, at, entry)
end

local function add_hook(event, entry)
  local hooks = remuda.hooks[event] or {}
  remuda.hooks[event] = hooks
  if entry.id ~= nil then
    for i = #hooks, 1, -1 do
      if hooks[i].id == entry.id and hooks[i].group == entry.group then table.remove(hooks, i) end
    end
  end
  insert_by_depth(hooks, entry)
end

local function check_hook_group(group)
  if type(group) == "string" and group:match("^remuda%-module:") then
    error("hook groups beginning with `remuda-module:` are reserved", 3)
  end
end

function remuda.on(event, fn, opts)
  if not nonempty(event) then
    error("a hook needs an event name", 2)
  end
  if type(fn) ~= "function" then
    error("a hook needs a function", 2)
  end
  opts = opts or {}
  check_hook_group(opts.group)
  if not optional_type(opts.depth, "number") then
    error("a hook depth must be a number", 2)
  end
  add_hook(event, { fn = fn, group = opts.group, id = opts.id, depth = opts.depth or 0,
    src = source_of(fn), errors = 0, owner = current_owner })
end
register("on", "Register a callback to run when an event fires. `opts`: `group`, `id` (same group+id replaces), `depth` (-100..100, lower first).", "on(event, fn, opts?) -> nil")

remuda.on("session_output", expect.on_output,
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
  local events = sorted_keys(remuda.hooks, event)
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
  if not nonempty(opts.id) then error("advice needs an id", 3) end
  if not optional_type(opts.depth, "number") then error("an advice depth must be a number", 3) end
end

local function remove_advice_id(list, id)
  for i = #list, 1, -1 do
    if list[i].id == id then table.remove(list, i) end
  end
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
  remove_advice_id(entry.list, opts.id)
  local advice = { id = opts.id, how = how, fn = fn, depth = opts.depth or 0, owner = current_owner }
  insert_by_depth(entry.list, advice)
  entry.trampoline = nil -- the chain changed: always compose afresh
  reattach(path, entry)
end
register("advise", "Wrap the function at a `remuda.*` path. `how`: around|before|after|override|filter_args|filter_return|before_while|before_until. `opts`: `id` (required; same id replaces), `depth` (-100 outermost).", "advise(path, how, fn, opts) -> nil")

function remuda.unadvise(path, id)
  local entry = advised[path]
  if not entry then return end
  remove_advice_id(entry.list, id)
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
  local paths = sorted_keys(advised, path)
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

function remuda.clear_hooks(opts)
  opts = opts or {}
  if opts.group == nil then
    error("clear_hooks needs a `group` — clearing every hook at once is not offered", 2)
  end
  check_hook_group(opts.group)
  remove_hooks(function(hook) return hook.group == opts.group end)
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
  if not nonempty(point) then return "a contribution needs a point name" end
  if not nonempty(id) then return "a contribution needs an id" end
  if type(entry) ~= "table" then return "a contribution entry must be a table" end
  if not optional_type(entry.order, "number") then return "a contribution order must be a number" end
end

local function check_contribution_owner(point, id, owner, level)
  local existing = contributions[point] and contributions[point][id]
  if existing and existing.owner ~= nil and existing.owner ~= owner then
    error("contribution " .. point .. "/" .. id .. " is owned by mod " .. existing.owner
      .. "; mod " .. tostring(owner or "<outside lifecycle>") .. " cannot replace it", level)
  end
end

function remuda.contribute(point, id, entry)
  local problem = contribution_problem(point, id, entry)
  if problem then error(problem, 2) end
  check_contribution_owner(point, id, current_owner, 3)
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

local function check_module_field(name, key)
  if core_fields[key] then
    error("mod " .. name .. " cannot replace remuda." .. key .. ", which core owns", 3)
  end
  local owner = field_owners[key]
  if owner and owner ~= name then
    error("mod " .. name .. " cannot replace remuda." .. key .. ", which mod " .. owner .. " owns", 3)
  end
  -- An unowned field that already exists (left by a legacy exec) is adopted
  -- only in the mod's own namespace, remuda._NAME_* or remuda.NAME_*.
  if not owner and remuda[key] ~= nil and not in_module_namespace(name, key) then
    error("mod " .. name .. " cannot take over remuda." .. key .. ": it may adopt existing fields"
      .. " only under remuda._" .. name .. "_* or remuda." .. name .. "_*", 3)
  end
end

local function set_module_field(name, key, value)
  if type(key) ~= "string" then error("mod " .. name .. " may only set string-named remuda fields", 2) end
  check_module_field(name, key)
  field_owners[key] = value ~= nil and name or nil
  remuda[key] = value
end
remuda._module_set_field = set_module_field

local scalar = {["nil"] = true, boolean = true, number = true, string = true}
local function clone_module_state(value, seen)
  local kind = type(value)
  if scalar[kind] then return value end
  if kind ~= "table" then
    error("module state migrations only support plain tables and scalar values", 0)
  end
  if getmetatable(value) ~= nil then
    error("module state migrations cannot clone tables with metatables", 0)
  end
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
    if not positive_integer(key, length) then
      error(label .. " must be a dense array", 0)
    end
  end
  return length
end

-- Source refresh must ask the active version before replacing any registrations.
function remuda._source_refresh_check(name)
  local active = modules[name]
  if not active then return end
  if not active.source_refresh_ready then
    error("source refresh deferred: active mod lacks source_refresh_ready; explicitly reload it when idle before using source refresh", 0)
  end
  if not active.resume then
    error("source refresh deferred: active mod lacks resume; explicitly reload it when idle before using source refresh", 0)
  end
  local reason = active.source_refresh_ready(active.state)
  if reason ~= nil then error("source refresh deferred: " .. tostring(reason) .. "; retry when idle", 0) end
end

local function module_version(candidate)
  if type(candidate) ~= "table" or candidate.api ~= "remuda-module-v1" then
    error("mod entry must return a remuda-module-v1 declaration", 0)
  end
  local version = candidate.state_version
  if not positive_integer(version, math.huge) then
    error("module state_version must be a positive integer", 0)
  end
  if type(candidate.initialize) ~= "function" then
    error("module declaration needs an initialize function", 0)
  end
  return version
end

local function validate_callbacks(candidate, keys)
  for _, key in ipairs(keys) do
    if not optional_type(candidate[key], "function") then
      error("module " .. key .. " must be a function", 0)
    end
  end
end

local function ready_timeout(candidate)
  local timeout_ms = candidate.timeout_ms
  if timeout_ms == nil then timeout_ms = 30000 end
  if candidate.ready ~= nil and not positive_integer(timeout_ms, 240000) then
    error("module timeout_ms must be an integer from 1 through 240000", 0)
  end
  if candidate.ready == nil and candidate.timeout_ms ~= nil then
    error("module timeout_ms requires a ready function", 0)
  end
  return timeout_ms
end

local function runnable(entry)
  return type(entry) == "table" and type(entry.run) == "function"
end

local function prepare_hooks(candidate)
  local hooks = candidate.hooks or {}
  local hook_count = array_length(hooks, "module hooks")
  for index = 1, hook_count do
    local hook = hooks[index]
    if not runnable(hook) or not nonempty(hook.event) then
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
    if not runnable(declared) then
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

local function prepare_schedules(candidate)
  local schedules = candidate.schedules or {}
  local schedule_count = array_length(schedules, "module schedules")
  for index = 1, schedule_count do
    local schedule = schedules[index]
    if type(schedule) ~= "table" or schedule_problem(schedule) then
      error("each module schedule needs a positive every, a run function, an optional finite non-negative after, and an optional non-empty name", 0)
    end
  end
  return schedules, schedule_count
end

local function check_advice_target(path)
  local found, parent, key = pcall(advice_slot, path)
  if not found or type(parent[key]) ~= "function" then
    error("module advice path " .. tostring(path) .. " holds no function", 0)
  end
end

local function prepare_advice(candidate)
  local declared_advice = candidate.advice or {}
  local advice_count = array_length(declared_advice, "module advice")
  for index = 1, advice_count do
    local advice = declared_advice[index]
    if not runnable(advice) or not ADVICE_KINDS[advice.how]
      or not nonempty(advice.id) then
      error("each module advice needs a path, a known how, an id and a run function", 0)
    end
    check_advice_target(advice.path)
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
    check_contribution_owner(point, entry.id, name, 0)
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
    if not positive_integer(from, version - 1)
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
      local migrated = migrate(clone_module_state(state, {}))
      if type(migrated) ~= "table" then
        error("module migration must return a state table", 0)
      end
      state = migrated
    end
  end
  return state
end

local empty_activation = {tools = {}, schedules = {}}
local function snapshot_tools(name, tool_names, previous)
  local saved_tools = {}
  local function save(key)
    saved_tools[key] = { remuda.tools[key], remuda._registry[key], module_tool_owners[key] }
  end
  for _, key in ipairs(tool_names) do save(key) end
  for _, key in ipairs((previous or empty_activation).tools) do save(key) end
  for key, owner in pairs(module_tool_owners) do
    if owner == name then save(key) end
  end
  return saved_tools
end

local function snapshot_schedules(name, previous)
  local saved_schedules, saved_owner_schedules = {}, {}
  for _, handle in ipairs((previous or empty_activation).schedules) do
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

local function owned_values(name, owners, values)
  local saved = {}
  for key, owner in pairs(owners) do
    if owner == name then saved[key] = values[key] end
  end
  return saved
end

local function snapshot_registrations(name, tool_names, previous)
  local saved_hooks = {}
  local saved_keys = keymaps and keymaps.save(name)
  local saved_advice = snapshot_advice()
  local saved_fields = owned_values(name, field_owners, remuda)
  for event, registered in pairs(remuda.hooks) do
    saved_hooks[event] = { table.unpack(registered) }
  end
  local saved_tools = snapshot_tools(name, tool_names, previous)
  local schedules, owned_schedules = snapshot_schedules(name, previous)
  local saved_contributions = snapshot_contributions()
  local saved_commands = owned_values(name, extension_command_owners, remuda._extension_commands)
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
  for _, old_name in ipairs((previous or empty_activation).tools) do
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
  local function owned_callback(key)
    if candidate[key] then
      return function(module_state) return with_owner(name, candidate[key], module_state) end
    end
  end
  local activation
  local start = candidate.start and function(started_state)
    activation.start_attempted = true
    local result = with_owner(name, candidate.start, started_state)
    activation.started = true
    activation.rollback = nil -- the current caller still holds its own rollback
    return result
  end
  activation = {
    version = version,
    state = state,
    tools = tool_names,
    schedules = schedule_handles,
    advice = {},
    contributions = declared_contributions,
    stop = owned_callback("stop"),
    start = start,
    commands = owned_callback("commands"),
    resume = owned_callback("resume"),
    started = false,
    start_attempted = false,
    source_refresh_ready = owned_callback("source_refresh_ready"),
    daemon_reload_ready = owned_callback("daemon_reload_ready"),
    ready = owned_callback("ready"),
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
    local known = registration_set(restored)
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

local function start_for_launch(activation, previous, commands_only, rollback)
  -- Only a deferred start needs the snapshot after this call completes.
  if commands_only and activation.commands and not (previous or empty_activation).started then
    if activation.start then activation.rollback = rollback end
    return nil
  end
  return activation.start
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

  -- A user may now own a key that removing this mod would expose.
  if previous and keymaps then keymaps.check_drop(name) end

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
  for _, handle in ipairs((previous or empty_activation).schedules) do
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
  local start = start_for_launch(activation, previous, commands_only, rollback)
  return true, state, start, rollback, activation.commands
end

-- REACTIVATE false is `exec`: ensure the mod is active and launch a
-- commands-only activation once; leave a started mod alone. Only `reload`
-- replaces an activation and re-runs its hooks (#116).
-- A `start` that failed rolls back (#129), so the next `exec` retries it.
function remuda._activate_module(name, candidate, reactivate, commands_only)
  if not nonempty(name) then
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
local function readiness_result(ready, message, timeout_ms)
  if message == nil then
    if ready == true then return { status = "ready" } end
    if ready == nil then return { status = "pending", timeout_ms = timeout_ms } end
  elseif ready == nil and type(message) == "string" then
    return { status = "failed", message = message }
  end
  return {
    status = "failed",
    message = "ready must return true, nil, or nil, message",
  }
end
function remuda._module_readiness(name)
  local module = modules[name]
  if not module or not module.ready then return { status = "ready" } end
  local ok, ready, message = pcall(module.ready, module.state)
  if not ok then return { status = "failed", message = tostring(ready) } end
  return readiness_result(ready, message, module.timeout_ms)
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


bundle.handles(remuda, register, nonempty, sorted_keys)
bundle.mcp(remuda, register, sorted_keys, quoted, caller_context)
bundle.input(remuda, register, nonempty, optional_type, positive_integer)
bundle.session_list(remuda, register, nonempty, positive_integer)
bundle.registry_formats(remuda, register, sorted_keys, quoted)
bundle.requirements(remuda, register, positive_integer)
bundle.builtins(remuda, expect.matches_screen, new_pending_handle)
bundle.process(remuda, register, optional_name, optional_type, positive_integer)

-- Everything defined so far is core's; a mod may not replace it (#145).
for key in pairs(remuda) do core_fields[key] = true end
