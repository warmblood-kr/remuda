local remuda, register, scope = ...
local with_owner = scope.call

local function timer_callback(owner, fn)
  if owner == nil then return fn end
  return function(...) return with_owner(owner, fn, ...) end
end
local native_timer_after = remuda._timer_after
local native_timer_every = remuda._timer_every
local native_timer_cancel_owner = remuda._timer_cancel_owner
remuda._timer_after = nil
remuda._timer_every = nil
remuda._timer_cancel_owner = nil
local function cancel_owner_timers(owner)
  if native_timer_cancel_owner then native_timer_cancel_owner(owner) end
end
function remuda.after(seconds, fn)
  local owner = scope.current()
  return native_timer_after(seconds, timer_callback(owner, fn), owner)
end
function remuda.every(seconds, fn)
  local owner = scope.current()
  return native_timer_every(seconds, timer_callback(owner, fn), owner)
end
register("after", "Run a callback once after a delay without blocking the Lua image; cancel with handle:cancel().", "after(seconds, fn) -> handle")
register("every", "Run a callback periodically without blocking the Lua image; cancel with handle:cancel(). If a callback finishes late, the next tick comes one interval after it ends, so the phase shifts and ticks do not burst to catch up.", "every(seconds, fn) -> handle")

return cancel_owner_timers
