remuda._final_output_order = {}
remuda.on("session_output", function(name, details)
    if name == "last-before-exit" then
        table.insert(remuda._final_output_order, "output:" .. tostring(details.version))
    end
end, { group = "final-output-test", id = "output" })
remuda.on("session_exited", function(name)
    if name == "last-before-exit" then
        table.insert(remuda._final_output_order, "exit")
    end
end, { group = "final-output-test", id = "exit" })
