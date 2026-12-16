local screen, dim = remuda.capture_styled("styled"), {}
for _, row in ipairs(screen.rows) do
  if row[1] and row[1].text:find("^ghost") then -- the output, not the echo
    for _, span in ipairs(row) do
      if span.text:find("%S") then
        dim[#dim + 1] = span.text:match("%S+") .. "=" .. tostring(span.dim)
      end
    end
  end
end
local c = screen.cursor
return table.concat(dim, " ") .. " cursor=" .. type(c.row) .. "," .. type(c.col) .. "," .. type(c.visible)
