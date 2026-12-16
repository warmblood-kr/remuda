local remuda, register, sorted_keys, quoted, caller_context = ...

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
  local context = caller_context()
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
