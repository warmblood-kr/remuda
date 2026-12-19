local remuda, register, scope, nonempty, positive_integer, arg_list = ...
local with_owner = scope.call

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
local module_tool_owners = {}
register("tools", "The `remuda.tool` registry table, keyed by tool name.", "table")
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

local function publish(word, owner)
  remuda.tools[word.name] = word
  module_tool_owners[word.name] = owner
  register(word.name, word.about, word.name .. "(" .. arg_list(word.args, word.needs) .. ") -> string")
end

function remuda.tool(spec)
  local word = make_tool(spec)
  local owner = scope.current()
  if owner then
    local run = word.run
    word.run = function(arguments, caller) return with_owner(owner, run, arguments, caller) end
  end
  publish(word, owner)
  return word
end
register("tool", "Define a word and export it as an MCP tool.", "tool(spec) -> word")

local function remove_tools(name, declared_tools)
  for tool_name, owner in pairs(module_tool_owners) do
    if owner == name and not declared_tools[tool_name] then
      remuda.tools[tool_name], remuda._registry[tool_name], module_tool_owners[tool_name] = nil, nil, nil
    end
  end
end

local function prepare_tools(name, tools, tool_count)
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

local function snapshot_tools(name, tool_names, previous)
  local saved_tools = {}
  local function save(key)
    saved_tools[key] = { remuda.tools[key], remuda._registry[key], module_tool_owners[key] }
  end
  for _, key in ipairs(tool_names) do save(key) end
  for _, key in ipairs(previous and previous.tools or {}) do save(key) end
  for key, owner in pairs(module_tool_owners) do
    if owner == name then save(key) end
  end
  return saved_tools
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

local function install_tools(name, tools, prepared_tools, state)
  for index, word in ipairs(prepared_tools) do
    local declared = tools[index]
    word.run = function(arguments, caller)
      return with_owner(name, declared.run, state, arguments, caller)
    end
    publish(word, name)
  end
end

local function restore_tools(saved_tools)
  for tool_name, saved in pairs(saved_tools) do
    remuda.tools[tool_name], remuda._registry[tool_name], module_tool_owners[tool_name] =
      saved[1], saved[2], saved[3]
  end
end

return {
  prepare = prepare_tools,
  save = snapshot_tools,
  remove = remove_tools,
  unregister = unregister_tools,
  install = install_tools,
  restore = restore_tools,
}
