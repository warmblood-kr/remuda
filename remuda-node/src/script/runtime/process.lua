local remuda, register, optional_name, optional_type, positive_integer = ...

local function validate_process(spec, label)
  if type(spec) ~= "table" then error(label .. " needs a spec table", 3) end
  if type(spec.argv) ~= "table" or #spec.argv == 0 then
    error(label .. " needs a non-empty `argv`", 3)
  end
  local invalid = label .. " argv must contain strings and a non-empty executable"
  if spec.argv[1] == "" then error(invalid, 3) end
  for _, arg in ipairs(spec.argv) do
    if type(arg) ~= "string" then error(invalid, 3) end
  end
end

local function invalid_cwd(spec)
  return spec.cwd ~= nil and (type(spec.cwd) ~= "string" or not utf8.len(spec.cwd))
end

local function process_start(spec)
  validate_process(spec, "a process")
  for _, key in ipairs({"on_line", "on_exit"}) do
    if not optional_name(spec[key]) then
      error("a process's `" .. key .. "`, when given, must be a non-empty string", 2)
    end
  end
  if invalid_cwd(spec) then
    error("process cwd must be an absolute path to an existing directory. Next: pass the directory's full path.", 2)
  end
  local id, refused = remuda._process_spawn(
    spec.argv, spec.on_line, spec.on_exit, spec.cwd, spec.env, spec.clear_env
  )
  if id == nil then error(refused, 2) end
  return id
end

local function process_timeout(spec)
  local timeout = spec.timeout
  if timeout == nil then return 5 end
  if type(timeout) ~= "number" or not (timeout > 0 and timeout <= 30) then
    error("process.run timeout must be positive and at most 30 seconds", 3)
  end
  return timeout
end

local function process_hold_lines(spec)
  local stdin_hold_until_lines = spec.stdin_hold_until_lines
  if stdin_hold_until_lines ~= nil and not positive_integer(stdin_hold_until_lines, 1000) then
    error("process.run stdin_hold_until_lines must be an integer from 1 through 1000. Next: pass a whole number in that range.", 3)
  end
  return stdin_hold_until_lines
end

local function process_run(spec)
  validate_process(spec, "process.run")
  if not optional_type(spec.stdin, "string") then
    error("process.run stdin must be a string", 2)
  end
  local timeout = process_timeout(spec)
  local stdin_hold_until_lines = process_hold_lines(spec)
  if invalid_cwd(spec) then
    error("process.run cwd must be an absolute path to an existing directory. Next: pass the directory's full path.", 2)
  end
  local result, refused = remuda._process_run(
    spec.argv, spec.stdin, timeout, spec.cwd, stdin_hold_until_lines, spec.env, spec.clear_env
  )
  if result == nil then error(refused, 2) end
  return result
end
remuda.process = setmetatable({ run = process_run, exit_event_has_id = true }, {
  __call = function(_, spec) return process_start(spec) end,
})
register("process", "Spawn an asynchronous plain-pipe child; process.run executes argv synchronously with bounded timeout and output. `env`, when given, sets string variables on top of the daemon's environment. `clear_env=true` starts with an empty environment before applying `env`; callers must pass every variable the child needs, including SystemRoot and PATH on Windows. Names cannot be empty or contain '=' or NUL; names and values must be strings, and values cannot contain NUL. On Windows, environment names are case-insensitive: names differing only by case refer to the same variable, and which value wins is undefined; do not pass both. `cwd`, when given, is an absolute path to an existing directory where the child starts. With `cwd`, a bare argv[1] is searched in the daemon's absolute PATH entries; without `cwd`, lookup uses the child's PATH. With `cwd`, `argv[1]` must be an absolute path or a bare command name, and a bare name is never searched in `cwd`. Use this word, not process.run, for a command that can take longer than 30 seconds.", "process{argv, on_line?, on_exit?(code, id), cwd?, env?, clear_env?} -> id; process.run(spec) -> {code, stdout, stderr, timed_out}")
register("process.run", "Run argv directly without a shell; inherits the daemon's environment unless `clear_env=true`, then applies `env` string variables. Callers using a cleared environment must pass every variable the child needs, including SystemRoot and PATH on Windows. Names cannot be empty or contain '=' or NUL; names and values must be strings, and values cannot contain NUL. On Windows, environment names are case-insensitive: names differing only by case refer to the same variable, and which value wins is undefined; do not pass both. Unless `cwd` is given, the child inherits the daemon's working directory. `cwd` is an absolute path to an existing directory where the child starts. With `cwd`, a bare argv[1] is searched in the daemon's absolute PATH entries; without `cwd`, lookup uses the child's PATH. With `cwd`, `argv[1]` must be an absolute path or a bare command name, and a bare name is never searched in `cwd`. Blocks the Lua image until exit or timeout (default 5s, max 30s; longer commands use remuda.process), captures each stream up to 1 MiB. `stdin_hold_until_lines`, when set to an integer from 1 through 1000, keeps stdin open until stdout has that many newlines, the child exits, or timeout. Surviving descendants can keep pipes open; at most 16 background output readers are allowed.", "process.run{argv, stdin?, timeout?, cwd?, stdin_hold_until_lines?, env?, clear_env?} -> {code, stdout, stderr, timed_out, signal?}")
