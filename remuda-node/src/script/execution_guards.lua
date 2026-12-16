local budget_expired = __remuda_budget_expired
local install_coroutine_hook = __remuda_install_coroutine_hook
local charge_coroutine = __remuda_charge_coroutine
local pack, unpack = table.pack, table.unpack
local function rethrow_if_expired()
  if budget_expired() then error("Lua execution limit exceeded", 0) end
end

local raw_pcall, raw_xpcall = pcall, xpcall
pcall = function(...)
  local result = pack(raw_pcall(...))
  rethrow_if_expired()
  return unpack(result, 1, result.n)
end
xpcall = function(fn, handler, ...)
  if type(handler) ~= "function" then
    local result = pack(raw_xpcall(fn, handler, ...))
    rethrow_if_expired()
    return unpack(result, 1, result.n)
  end
  local function guarded_handler(err)
    local handled = pack(raw_pcall(handler, err))
    rethrow_if_expired()
    if not handled[1] then error(handled[2], 0) end
    return unpack(handled, 2, handled.n)
  end
  local result = pack(raw_xpcall(fn, guarded_handler, ...))
  rethrow_if_expired()
  return unpack(result, 1, result.n)
end

local co = coroutine
local raw_create, raw_resume = co.create, co.resume
co.create = function(fn)
  charge_coroutine()
  return raw_create(fn)
end
co.resume = function(thread, ...)
  charge_coroutine()
  install_coroutine_hook(thread)
  local result = pack(raw_resume(thread, ...))
  if not result[1] then rethrow_if_expired() end
  return unpack(result, 1, result.n)
end
co.wrap = function(fn)
  local thread = co.create(fn)
  return function(...)
    local result = pack(co.resume(thread, ...))
    if not result[1] then error(result[2], 0) end
    return unpack(result, 2, result.n)
  end
end
