local remuda, register, current_owner, nonempty, caller_context, owned_values = ...

-- Installed mods may claim a manifest-declared shell command. The core
-- forwards its remaining words here after the mod has been explicitly
-- loaded; it never imports an extension's command parser.
remuda._extension_commands = {}

local extension_command_owners = {}

function remuda.extension_command(name, handler)
  if not nonempty(name) then error("a mod command needs a name", 2) end
  if type(handler) ~= "function" then error("a mod command needs a handler", 2) end
  remuda._extension_commands[name] = handler
  extension_command_owners[name] = current_owner()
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

register("_extension_commands", "Handlers registered for installed mod commands.", "table")
register("extension_command", "Register a handler for an installed mod command. Its caller table includes advisory daemon-derived kind, session and instance_id fields, plus forwarded env/stdin values; kind outside does not establish operator identity.", "extension_command(name, handler(args, caller)) -> nil")
register("_dispatch_extension_command", "Dispatch arguments and caller context to a loaded mod command handler.", "_dispatch_extension_command(name, args, caller) -> value")
register("_exec_commands_only", "Register commands without falling back to a module start.", "_exec_commands_only(name) -> nil")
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

local function remove_commands(name)
  for command, owner in pairs(extension_command_owners) do
    if owner == name then remuda._extension_commands[command], extension_command_owners[command] = nil, nil end
  end
end

local function restore_commands(name, saved)
  remove_commands(name)
  for command, handler in pairs(saved) do
    remuda._extension_commands[command], extension_command_owners[command] = handler, name
  end
end

return {
  remove = remove_commands,
  save = function(name) return owned_values(name, extension_command_owners, remuda._extension_commands) end,
  restore = restore_commands,
}
