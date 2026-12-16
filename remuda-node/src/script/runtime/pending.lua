local remuda, register, optional_type = ...

register("pending", "Return a bounded handle for an extension command's deferred result, including secret and visible line prompts.", "pending({timeout?, on_cancel?}) -> handle")
register("_pending_create", "Create a private pending reply handle.", "_pending_create(timeout?) -> id, handle")
register("_pending_events", "Drain pending completion and cancellation notifications.", "_pending_events() -> {{id, reason?}...}")

local pending_cancel_handlers = {}
local pending_secret_handlers = {}
local pending_line_handlers = {}
local function new_pending_handle(timeout, on_cancel)
  local id, native_handle = remuda._pending_create(timeout)
  if on_cancel then pending_cancel_handlers[id] = on_cancel end
  local handle = {}
  handle.__remuda_pending_handle = native_handle
  function handle:resolve(...) return native_handle:resolve(...) end
  function handle:reject(...) return native_handle:reject(...) end
  local function check_prompt(prompt, method)
    if type(prompt) ~= "table" or type(prompt.label) ~= "string" or type(prompt.callback) ~= "function" then
      error(method .. " needs a label and callback", 3)
    end
  end
  local function remember(handlers, prompt_id, callback)
    handlers[id] = handlers[id] or {}
    handlers[id][prompt_id] = callback
    return prompt_id
  end
  function handle:prompt_secret(prompt)
    check_prompt(prompt, "prompt_secret")
    local prompt_id = native_handle:prompt_secret(prompt.label)
    return remember(pending_secret_handlers, prompt_id, prompt.callback)
  end
  function handle:prompt_line(prompt)
    check_prompt(prompt, "prompt_line")
    for _, key in ipairs({"default", "preface"}) do
      if not optional_type(prompt[key], "string") then
        error("prompt_line " .. key .. " must be a string", 2)
      end
    end
    local prompt_id = native_handle:prompt_line(prompt.label, prompt.default, prompt.preface)
    return remember(pending_line_handlers, prompt_id, prompt.callback)
  end
  return handle
end
function remuda.pending(options)
  if type(options) ~= "table" then
    error("pending needs an options table", 2)
  end
  local timeout = options.timeout
  if timeout ~= nil and (type(timeout) ~= "number" or timeout <= 0 or timeout > 300) then
    error("pending timeout must be a positive number no greater than 300 seconds", 2)
  end
  local on_cancel = options.on_cancel
  if not optional_type(on_cancel, "function") then
    error("pending on_cancel must be a function", 2)
  end
  return new_pending_handle(timeout, on_cancel)
end

-- Remove the callback before running user code, which can open a new prompt.
local function take_prompt(handlers, event)
  local callbacks = handlers[event.id]
  if not callbacks then return end
  local callback = callbacks[event.prompt_id]
  callbacks[event.prompt_id] = nil
  if next(callbacks) == nil then handlers[event.id] = nil end
  return callback
end

local function deliver_prompts(handlers, events, field)
  for _, event in ipairs(events) do
    local callback = take_prompt(handlers, event)
    if callback then
      local ok = pcall(callback, event[field], event.error)
      if not ok then
        io.stderr:write("remuda.pending prompt callback failed\n")
      end
    end
  end
end

local function deliver_pending_events()
  for _, event in ipairs(remuda._pending_events()) do
    local callback = pending_cancel_handlers[event.id]
    pending_cancel_handlers[event.id] = nil
    pending_secret_handlers[event.id] = nil
    pending_line_handlers[event.id] = nil
    if event.reason and callback then
      local ok, err = pcall(callback, event.reason)
      if not ok then
        io.stderr:write("remuda.pending on_cancel failed: " .. tostring(err) .. "\n")
      end
    end
  end
  deliver_prompts(pending_secret_handlers, remuda._pending_secret_events(), "secret")
  deliver_prompts(pending_line_handlers, remuda._pending_line_events(), "line")
end

return new_pending_handle, deliver_pending_events
