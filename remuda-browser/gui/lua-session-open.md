# Experimental Lua policy for opening a session

Start a new Browser process with `REMUDA_BROWSER_SESSION_OPEN_LUA` pointing to an absolute path on a local disk. This experiment uses the process environment, so a Browser already running without it must be closed first. For example, save this as `open.lua` and launch from a shell:

```lua
-- The sidebar opens the eligible session's Conversation.
return "session.open_chat"
```

```sh
REMUDA_BROWSER_SESSION_OPEN_LUA="$PWD/open.lua" remuda-gui
```

Click a running session in the sidebar or focus its row and press Enter. Edit the file to return `"default"` and open the same session again to restore native mode selection. The native preference and compact-layout defaults still apply. The script receives only `compact`, a boolean indicating the existing compact mobile layout heuristic.

Rust resolves the current session instance and checks that its inbox supports Conversation before consulting the policy. Each activation uses a fresh Lua state with no host API or standard library in the script environment. Source is limited to 16 KiB, Lua memory to 256 KiB and execution to 10,000 VM instructions. A missing file, invalid result, or script failure uses the normal open path. The manual mode buttons and explicit notification destinations still use their own native handlers.

## Candidate behavior hooks

| Candidate | Lua choice | Rust owns |
| --- | --- | --- |
| Node details session row | Native selection or open Conversation | Exact row binding and the existing selection-only default |
| Drive file open | Native split or focus the reader after a successful open | Drive grant, origin, revision, result handling and document focus |
| TUI session open in Browse mode | Native action or navigate to Conversation | Key dispatch mode, modal priority and instance validation |
| Reply notification presentation | Native destination presentation or another supported view of the same reply | Exact peer, thread and message, authorization and return focus |
| Explicit Review action | A predefined sequence, such as thread then related document | Per-step identity and authorization checks, cancellation and error recovery |

Try Drive as the second distinct action. It can reuse the Browser's existing document focus operations after access succeeds and test whether the small policy interface generalizes to a second transition. A TUI adapter can then be evaluated against its own input modes. Notification choices and multi-step actions need their own acceptance scenarios.

## Drive reader focus

Set `REMUDA_BROWSER_DRIVE_OPEN_LUA` to the absolute path of a local policy returning `"document.focus"` or `"default"`. Click a Drive file or open it from the Drive list with the keyboard. The policy can move keyboard focus to the reader once the latest requested document opens successfully. It applies while Drive still holds focus and preserves the native split layout. The decision is made when the file is requested, so edits take effect at the next open. Document links and background results use the native behavior.

The same session policy applies when you click a running row in Node Details. The native behavior there selects the session without attaching the terminal composer.

## TUI Browse

Set `REMUDA_TUI_SESSION_OPEN_LUA` to the absolute path of a local policy returning `"session.open_chat"` or `"default"` before launching the TUI. An unmodified Enter from the session list can open the selected session's Conversation if its instance is current and an inbox is available. The TUI sets `compact` to false. Explicit key bindings, visual selection, permission overlays, terminal focus, and Compose retain their native dispatch.

## Reply notifications

Set `REMUDA_BROWSER_REPLY_OPEN_LUA` to a local policy returning `"notification.session_chat"` to reveal a reply in the selected session's Conversation when that exact source and thread are already open there. Other replies open the existing Threads view. The normal notification path still requests the exact message from its original Inbox.
