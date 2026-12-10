# Remuda

Keep coding agents running in named terminal sessions. Return to their
terminals in Remuda Browser or the TUI. In Browser, follow the conversation
and open Drive files beside the terminal.

[Run here](#install) ·
[Connect over SSH](https://warmblood-kr.github.io/remuda/getting-started.html#connect-to-an-existing-host) ·
[Add Butler](#install-remuda-with-butler) ·
[Website](https://warmblood-kr.github.io/remuda/) ·
[Getting started](https://warmblood-kr.github.io/remuda/getting-started.html) ·
[Reference](docs/reference.md)

## Desktop workspace

[![Remuda Browser showing a session tree, release checks, and an HTML dashboard mockup](docs/assets/browser-html-workspace.png)](docs/assets/browser-html-workspace.png)

Open a session locally with `remuda gui` or reach an existing host over SSH
with `remuda browser --gui HOST`. The host keeps the sessions running.
See the [Browser guide](remuda-browser/gpui/README.md),
[chat screenshot](docs/assets/browser-release-chat.png), or
[Drive screenshot](docs/assets/browser-html-drive.png).

### Open a VFS document for a Browser reader

Open a file from the **Drive** tab or send its link to a connected Browser.
See [document delivery commands and receipts](docs/reference.md#open-a-vfs-document-for-a-browser-reader).

## Install

### Install the Browser nightly

Browser runs on Apple silicon macOS and x64 Windows. The nightly also
provides the terminal workspace on x64 Linux.

**macOS or Linux**

```sh
curl -fsSL https://warmblood-kr.github.io/remuda/install.sh | REMUDA_CHANNEL=nightly sh
```

**Windows PowerShell**

```powershell
$env:REMUDA_CHANNEL='nightly'
irm https://warmblood-kr.github.io/remuda/install.ps1 | iex
```

Run `remuda gui` for Browser or `remuda` for the TUI.

### Install Remuda with Butler

When you want task delegation and handoffs, install the optional Butler mod.

```sh
remuda mod install warmblood-kr/remuda-butler
remuda butler --agent codex
```

See [the Butler guide](https://warmblood-kr.github.io/remuda-butler/)
for configuration and the optional Matrix bridge.

### Install or upgrade each component

Run `remuda upgrade --list` for an inventory. See the
[component guide](docs/reference.md#install-or-upgrade-each-component) for
client-only setup, updates, rollback, and daemon installation.

## Terminal and CLI

```sh
remuda run claude      # start an installed coding agent
remuda ls              # list sessions
remuda attach claude   # return to the session
```

Detach with `Ctrl-\` to leave the session running.
See the [CLI reference](docs/reference.md#terminal-and-cli) for more.

## How the pieces fit

- **Cluster.** Admitted nodes hold Drive copies and can access another
  node’s operator Inbox with permission.
- **Drive.** Agents can read shared skills, and Browser opens documents
  beside the terminal. Both use the same file addresses.
- **Inbox and Chat.** Browser Chat opens threads and sends replies to the
  Inbox that owns the conversation.
- **Embedded Lua.** The daemon runs hooks, MCP tools, and mods. Butler is
  a mod that coordinates sessions and sends handoffs.

[See how it works](https://warmblood-kr.github.io/remuda/#how-it-works) ·
[Drive](docs/vfs.md) · [Lua and mods](docs/lua.md) ·
[Paired Browser](docs/operator-browser.md) ·
[Architecture and build](docs/reference.md#architecture)

[MIT license](LICENSE)
