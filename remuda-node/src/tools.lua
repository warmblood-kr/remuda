-- Private chunks supplied by the host. Only this file chooses installation order.
local bundle = ...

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

-- One row per word, Rust's own bindings included (`script.rs`'s `WORDS`
-- populates this table before this file loads) — `remuda doc` reads it.
local function register(name, about, signature)
  remuda._registry[name] = { name = name, about = about, signature = signature }
end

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

local function owned_values(name, owners, values)
  local saved = {}
  for key, owner in pairs(owners) do
    if owner == name then saved[key] = values[key] end
  end
  return saved
end

-- Equal depths retain registration order, including after replacement.
local function insert_by_depth(entries, entry)
  local at = #entries + 1
  while at > 1 and (entries[at - 1].depth or 0) > entry.depth do at = at - 1 end
  table.insert(entries, at, entry)
end

local function registration_set(items)
  local set = {}
  for _, item in ipairs(items or {}) do set[item] = true end
  return set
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

-- Capture host capabilities before installing any user-visible callbacks.
local arg_list, quoted = bundle.registry_formats(remuda, register, sorted_keys)

local scope = bundle.owner(remuda, register, owned_values)
local cancel_owner_timers = bundle.timers(remuda, register, scope)

local keymaps
if remuda._keymap_factory then
  local api
  api, keymaps = remuda._keymap_factory(scope.current,
    remuda._keymap_validate, remuda._keymap_config_status, remuda._keymap_validate_help, register)
  for name, fn in pairs(api) do remuda[name] = fn end
  remuda._keymap_factory, remuda._keymap_validate, remuda._keymap_config_status, remuda._keymap_validate_help = nil, nil, nil, nil
end

local extensions = bundle.extension_commands(remuda, register, scope.current,
  nonempty, caller_context, owned_values)
local new_pending_handle, deliver_pending_events = bundle.pending(remuda, register, optional_type)
_G.__remuda_pending_tick = deliver_pending_events

local tool_registry = bundle.registry(remuda, register, scope, nonempty, positive_integer, arg_list)

local expect = bundle.expect(remuda, register, nonempty)
local scheduler = bundle.schedules(remuda, register, scope,
  optional_name, registry_keys, expect, deliver_pending_events)

-- Hooks and Advice use the same ordering rules and owner context.
local events = {
  scope = scope, nonempty = nonempty, optional_type = optional_type,
  sorted_keys = sorted_keys, insert_by_depth = insert_by_depth,
}
local hook_registry = bundle.hooks(remuda, register, events, registration_set)
remuda.on("session_output", expect.on_output,
  { group = "remuda.expect", id = "session-output" })

local advice_registry = bundle.advice(remuda, register, events)

local points = bundle.contributions(remuda, register, scope.current, nonempty, optional_type, array_length)
local mod_state = bundle.state(scope.call, positive_integer)

-- Opt-in lifecycle-managed mods keep their initialized state in the image and
-- declare registrations as data. Reload stages the declaration and migrations
-- before replacing the mod's hook group and tools.
local registries = {
  tools = tool_registry, schedules = scheduler, hooks = hook_registry,
  advice = advice_registry, contributions = points, commands = extensions,
  keymaps = keymaps, fields = scope,
}
local prepare_manifest = bundle.manifest({
  nonempty = nonempty, positive_integer = positive_integer,
  optional_type = optional_type, array_length = array_length,
}, registries, mod_state)
local modules = bundle.lifecycle(remuda, register, registries, {
  prepare = prepare_manifest, state = mod_state, nonempty = nonempty,
  cancel_timers = cancel_owner_timers, registration_set = registration_set,
})
bundle.readiness(remuda, register, modules)

bundle.handles(remuda, register, nonempty, sorted_keys)
bundle.mcp(remuda, register, sorted_keys, quoted, caller_context)
bundle.input(remuda, register, nonempty, optional_type, positive_integer)
bundle.session_list(remuda, register, nonempty, positive_integer)
bundle.requirements(remuda, register, positive_integer)
bundle.builtins(remuda, expect.matches_screen, new_pending_handle)
bundle.process(remuda, register, optional_name, optional_type, positive_integer)

-- Everything defined so far is core's; a mod may not replace it (#145).
scope.seal()
