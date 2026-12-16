local remuda, register, positive_integer = ...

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
local version_keys = {"spec_version", "report_version"}
-- Unit-test images load this file without the native cli binding.
if remuda.cli then
  local function feature_count(features)
    if type(features) ~= "table" then return nil end
    -- With distinct positive integer keys, count == maximum proves density.
    local n, last = 0, 0
    for key, value in next, features do
      if not positive_integer(key, 1024) or type(value) ~= "string" then return nil end
      n, last = n + 1, math.max(last, key)
    end
    if n == last then return n end
  end

  local function current_capabilities()
    local cli = rawget(remuda, "cli")
    if type(cli) ~= "table" then return end
    local getter = rawget(cli, "capabilities")
    if type(getter) ~= "function" then return end
    local called, caps = pcall(getter)
    if called and type(caps) == "table" then return caps end
  end

  local function required_versions(need)
    local versions = {}
    for _, key in ipairs(version_keys) do
      local value = rawget(need, key)
      if value ~= nil and math.type(value) ~= "integer" then return nil end
      if value then versions[#versions + 1] = {key = key, value = value} end
    end
    return versions
  end

  local function missing_capabilities(caps, versions, features, n)
    local missing = {}
    for _, item in ipairs(versions) do
      local key, version = item.key, item.value
      if not cap_list_has(caps, key .. "s", version) then
        missing[#missing + 1] = key .. " " .. version
      end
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
    local versions = required_versions(need)
    if not versions then return false, bad end
    local features = rawget(need, "features")
    if features == nil then features = {} end
    local n = feature_count(features)
    if not n then return false, bad end
    local caps = current_capabilities()
    if not caps then
      return false, "remuda: this core predates CLI capabilities; upgrade it." .. next_line
    end
    local missing = missing_capabilities(caps, versions, features, n)
    if #missing == 0 then return true end
    return false, "remuda: this core is too old: missing " .. table.concat(missing, ", ") .. "." .. next_line
  end
  register("cli.require", "Check remuda.cli.capabilities() before sending a v2 spec: need = {features?, spec_version?, report_version?}. Returns true, or false and a diagnostic ending in 'Next: remuda upgrade'; a core without capabilities counts as old.", "cli.require(need) -> true | false, text")
end
