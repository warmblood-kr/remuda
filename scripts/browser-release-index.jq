def nightly_rank:
  (capture("^(?<major>[0-9]+)\\.(?<minor>[0-9]+)\\.(?<patch>[0-9]+)-nightly\\.(?<time>[0-9]{14})\\.(?<sha>[0-9a-f]{7})$")
   // error("invalid Browser nightly version"))
  | [(.major | tonumber), (.minor | tonumber), (.patch | tonumber), .time, .sha];

if .schema != 1 then
  error("unsupported Browser index schema")
elif any(.nightly[]?; (.version | nightly_rank) > ($version | nightly_rank)) then
  .
elif any(.nightly[]?; .version == $version) and .nightly != $candidate[0] then
  error("Browser version already identifies different assets")
else
  .nightly = $candidate[0]
end
