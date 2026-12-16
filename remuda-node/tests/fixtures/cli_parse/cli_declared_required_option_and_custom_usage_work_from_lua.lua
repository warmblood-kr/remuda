(function()
  local spec = {
    version = 2, report_version = 2,
    requires = {"option_required", "custom_usage"},
    name = "remuda",
    verbs = {go = {
      about = "Run the command", usage = "go --token TOKEN",
      next = "remuda go --token TOKEN",
      options = {{long = "token", value = "TOKEN", help = "Access token", required = true}}
    }}
  }
  local missing = remuda.cli.parse(spec, {"go"})
  local help = remuda.cli.parse(spec, {"go", "--help"})
  return missing.text .. "\\n" .. help.text
end)()
