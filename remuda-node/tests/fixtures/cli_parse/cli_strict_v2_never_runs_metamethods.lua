(function()
  local hits = 0
  local s = {version=2, report_version=2, name="remuda",
    verbs={go={next="remuda", args={{name="X", help="x", required=false}}}}}
  setmetatable(s, {__index=function(t, k)
      hits = hits + 1
      if k == "options" then t.verbs.go.args[1].name = 5 end
  end})
  local r = remuda.cli.parse(s, {"go", "value"})
  r.hits = hits
  return r
end)()
