(function()
  local raw = {name=spec.name, options=spec.options, verbs=spec.verbs, typo=1, version=1}
  local seen = {}
  setmetatable(raw, {__index=function(_, k)
      if k == "version" or k == "report_version" or k == "requires" then seen[#seen + 1] = k end
  end})
  raw.version = nil
  local r = remuda.cli.parse(raw, {"send", "a", "x"})
  r.touched = #seen
  return r
end)()
