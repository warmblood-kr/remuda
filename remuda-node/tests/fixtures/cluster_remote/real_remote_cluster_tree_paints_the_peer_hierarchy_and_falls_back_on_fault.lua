remuda.session_order = function(rows)
    local out = {}
    for _, row in ipairs(rows) do
        if row.name == "tree-parent" then
            out[#out + 1] = { name = row.name, depth = 0 }
        end
    end
    for _, row in ipairs(rows) do
        if row.name ~= "tree-parent" then
            out[#out + 1] = { name = row.name, depth = 1 }
        end
    end
    return out
end
remuda.session_list_decorate = function()
    return { layout = "compact", agent_kind = "codex", description = "R1DETAIL" }
end
