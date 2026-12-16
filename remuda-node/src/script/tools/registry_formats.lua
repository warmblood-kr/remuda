local remuda, register, sorted_keys = ...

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

local registry_formats = {json = registry_json, markdown = registry_markdown, rst = registry_rst}
function remuda._registry_dump(format)
  if format == nil then format = "rst" end
  local render = registry_formats[format]
  if not render then error("unknown documentation format: " .. tostring(format), 0) end
  return render(registry_rows())
end
register("_registry_dump", "Render the live word registry as documentation.", "_registry_dump(format?) -> string")

return arg_list, quoted
