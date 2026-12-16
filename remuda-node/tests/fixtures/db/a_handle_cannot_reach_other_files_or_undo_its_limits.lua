local db = assert(open("m", "reach"))
local out = {}
for _, sql in ipairs({
  "ATTACH DATABASE '" .. victim .. "' AS v",
  "VACUUM INTO '" .. victim .. "'",
  "PRAGMA journal_mode = DELETE",
  "PRAGMA max_page_count = 999999999",
  "PRAGMA writable_schema = ON",
  "PRAGMA user_version = 3",
}) do
  local ok, err = db:exec(sql)
  out[#out + 1] = ok and ("allowed " .. sql) or err:match("^(%a+):")
end
out[#out + 1] = db:query("PRAGMA user_version")[1].user_version
return table.concat(out, ",")
