# remuda

Remuda keeps coding-agent sessions running and gives you a desktop workspace
for their terminals and project documents. Use Butler to coordinate agents and
handoffs, or use Remuda on its own.

## Desktop workspace

[![Remuda Browser on macOS with the session tree, the Atlas release-check terminal, and an HTML release preview with a dashboard mockup side by side](docs/assets/browser-html-workspace.png)](docs/assets/browser-html-workspace.png)

Install the [desktop nightly](#install-the-browser-nightly) on Apple silicon
macOS or x64 Windows. Open Remuda from the menu bar or tray, or run
`remuda gui` to work with local sessions and admitted cluster peers. Run
`remuda browser --gui HOST` to open a remote workspace over SSH.

**Sessions and terminal.** Pick a running session from the tree and keep
working in its terminal.

[![Remuda Browser session tree with local and peer sessions and the selected Atlas release terminal](docs/assets/browser-release-terminal.png)](docs/assets/browser-release-terminal.png)

**Session chat.** Switch to the conversation view for messages and handoffs
associated with the selected session.

[![Remuda Browser in chat mode with the Atlas release handoff and a link to the HTML release preview](docs/assets/browser-release-chat.png)](docs/assets/browser-release-chat.png)

**Drive and documents.** Open Markdown, HTML, or images from Drive. A wide
window can keep a document and terminal visible together. [View the Drive tree](docs/assets/browser-html-drive.png),
[open the example HTML document](https://warmblood-kr.github.io/remuda/demos/atlas-release-preview.html),
or read the [desktop and Document Browser guide](remuda-browser/gpui/README.md).

The screenshots show a macOS development build with example data. See the
[capture details](remuda-browser/gpui/README.md#desktop-capture-and-verification).

## Terminal and CLI

```sh
remuda                 # open the herd: a list on the left, the selected session on the right
remuda run claude      # start claude and ride it, in one act — the session names itself
remuda attach claude   # go back to one; Ctrl-\ detaches
remuda ls              # what is running
remuda send claude "don't merge #12 until the migration lands"
```

Five lines, and four of them are optional. A verb is on the command line only if
it **needs a terminal**, must **survive the shell's own quoting**, or **renders
for a human** in a way the Lua image cannot. Everything else — `new`, `close`,
`capture`, `insert`, `key`, `click` — is in Lua, where it costs no front page:

```sh
remuda -e 'remuda.close("build")'
```

One screen and no prefix key. The list is always on the left and the selected
session is always on the right; what moves is **focus**. With focus on the list
the keys drive remuda; with focus on the session every key — `x` and `q`
included — is typed into the pty, and `Ctrl-\` brings focus back. The border
says which, always, which is the part tmux leaves in your head.

```
↑↓ select   ⏎ enter   n new   x kill   h/l pan a cropped preview   q quit
```

One key rather than a prefix, because a prefix exists to open a *namespace* and
there is exactly one command from inside a session. One keypress is also one
byte, so it carries no inter-key timing for a stack of nested ttys to mangle.
`Ctrl-\` is the key `remuda attach` already leaves by, not a second one.

⚠ A program that takes the whole screen and every key — vim, a nested tmux, an
agent's own TUI — can swallow `Ctrl-\` before remuda sees it. `remuda attach`
has always had that ceiling and this shares it.

Run `remuda` in a terminal or open the desktop app to start. If the local
daemon is ready, Remuda opens the workspace. Otherwise choose **Use this device**
to install or start the daemon, or choose **Connect to another device** to open
an existing SSH workspace. The local and SSH workspaces share the desktop
layout. `remuda browser --gui HOST` selects a remote host directly.

Use `remuda browser user@host` to browse gateway sessions in your terminal.
On a clustered gateway, press `F6` or `c` to browse admitted cluster nodes.
The client uses your SSH configuration and host verification,
including SSH aliases that specify a custom port. The remote login account
needs `remuda` on its PATH and a running daemon. The client needs the Remuda
CLI and an SSH client and can connect without local daemon or cluster
membership. If the remote Remuda predates the workspace helper, Browser opens
the remote terminal interface.

### View a terminal and a document together

In a wide desktop workspace, open a document to show it beside the terminal.
Each pane header can maximize that pane and restore the split. The terminal draft and
open document tabs stay available when their pane is hidden.

In the cluster TUI, press `d` while navigating to switch between Sessions
and Drive. Use the arrows and Enter to browse or open a text document. In
the workspace, Tab moves focus between the terminal and document, and `z`
maximizes or restores the focused pane. Exit terminal input mode first to
use workspace shortcuts from the terminal.

### Open a VFS document for a Browser reader

From the Remuda session that wrote the file, publish it to Drive and request
an open in the active workspace:

```sh
remuda vfs put ./design.md remuda:///project/design.md
remuda browser open-document remuda:///project/design.md
```

The command prints a JSON receipt. Check its status and share the URI if the
reader needs to open it manually. The [Document Browser guide](remuda-browser/gpui/README.md#open-a-document-from-a-session)
covers request IDs, multiple windows, permissions, and the legacy credential
route.

Direct attach enables terminal mouse input by default. The wheel scrolls the
session's retained history when its program has mouse reporting off; when the
program tracks the mouse, reports go to that program. Press `Ctrl-]` to toggle
mouse handling during an attach, or use `remuda attach NAME --mouse=false` to
start with it off. The option can appear before or after `NAME`. On Windows,
ConPTY may strip terminal mouse reports, so use PageUp and PageDown to scroll
history if the wheel has no effect. Hold Option while dragging to select text
in Terminal.app or iTerm2; most other terminals use Shift-drag.

A session whose program exits closes itself and leaves the list. Set
`REMUDA_KEEP_EXITED=1` in the daemon's environment to keep it listed as `dead`
instead — its last screen is the evidence for why it died.

remuda enters the alternate screen, so **leaving looks like leaving**: your own
scrollback and prompt come back, and a line says how to get back.

To record the bytes your terminal sends while attached, set
`REMUDA_TRACE_INPUT=/tmp/remuda-input.hex` before `remuda attach NAME`. Remuda
appends one line per input read, with a Unix timestamp and the bytes in
lowercase hexadecimal. This helps diagnose terminal-specific wheel behavior.

On macOS, fresh daemons at Remuda's built-in runtime path keep their sockets
there and store locks, session-host credentials, and recovery records under
`~/Library/Application Support/Remuda/session-hosts/`. On Linux, fresh
daemons keep their sockets under `$XDG_RUNTIME_DIR/remuda/` or the existing
`/tmp/remuda-$USER/remuda/` fallback, and store state under
`${XDG_STATE_HOME:-$HOME/.local/state}/remuda/session-hosts/`.

Host state belongs to the current boot, so a daemon restart can rediscover
running hosts and a system reboot starts with an empty session inventory.
Old boot directories may remain on disk. On Linux, protected state also
belongs to its original PID namespace for that boot. Restart Remuda inside
the same container to recover its sessions. A replacement container sharing
the previous container's state and socket paths needs a fresh daemon
namespace. Remuda refuses protected state when its procfs does not show
the local PID namespace or access to PID 1's start time is restricted.

An existing daemon namespace keeps its legacy layout while its socket,
lock, or host directory is present. To switch, end its sessions, confirm
their hosts have exited, and stop its daemon. Move that namespace's old
`<server>.sock`, `<server>.sock.lock`, and `<server>.sock.hosts` entries
aside if present, then restart. Leave neighboring daemon namespaces in
place. To downgrade a protected namespace to a build that predates split
state, drain and stop it first, then move its runtime entries aside so
the older build starts with a fresh inventory.

Explicit socket paths and `REMUDA_RUNTIME_DIR` overrides use the legacy
layout by default. To opt in on macOS or Linux, set
`REMUDA_SESSION_HOST_STATE_DIR` to a private absolute directory owned by
your user with mode `0700` before starting a fresh namespace. Use the same
setting on subsequent starts, including after a restart.

On Linux and macOS, a running host can recreate a missing authentication file
from the key it already holds if the original private directory is intact.
The host checks about every 30 seconds and leaves existing files untouched.
Use session close to end access to the host.

## Cascading spawn

![A terminal session tree: butler has spawned a lead session, which has in
turn spawned several of its own worker sessions, shown nested in the
sidebar](docs/remuda-cascading-spawn.png)

The butler spawns a lead; a worker can spawn its own workers (cascading).

## Install

### Install the Browser nightly

On Apple silicon macOS and x64 Windows, the nightly installs the CLI and
matching desktop GUI.

**macOS**

```sh
curl -fsSL https://warmblood-kr.github.io/remuda/install.sh | REMUDA_CHANNEL=nightly sh
remuda gui
```

If the install directory is outside your `PATH`, run `~/.local/bin/remuda gui`.

**Windows (PowerShell)**

```powershell
$env:REMUDA_CHANNEL='nightly'; irm https://warmblood-kr.github.io/remuda/install.ps1 | iex
remuda gui
```

For a remote workspace, run `remuda browser --gui HOST` with an SSH host or
alias instead. Open a new terminal if the installer just updated your `PATH`.

### Install Remuda with Butler

No stable release has been published yet (see [Channels](#channels) below),
so install from `nightly` — every commit on `main`:

**Linux** (x86_64) and **macOS** (Apple Silicon/aarch64):

```sh
curl -fsSL https://warmblood-kr.github.io/remuda/install.sh | REMUDA_CHANNEL=nightly REMUDA_INSTALL_BUTLER=1 sh
```

It downloads a signed-by-checksum tarball, verifies it against the release's
`SHA256SUMS`, installs `remuda` in `~/.local/bin`, and installs the Butler mod.
Set `REMUDA_INSTALL_DIR` to put Remuda elsewhere. This installs the mod without
asking you to create a Matrix token or config; the command ends by printing
`Next: remuda butler doctor`.

Nightly does not publish an ARM Linux (`aarch64-linux`) or Intel Mac
(`x86_64-apple-darwin`) binary; build from source on those platforms.

**Windows** (x86_64), in PowerShell:

```powershell
$env:REMUDA_CHANNEL='nightly'; $env:REMUDA_INSTALL_BUTLER='1'; irm https://warmblood-kr.github.io/remuda/install.ps1 | iex
```

The tarball is verified against `SHA256SUMS`, Remuda is installed in
`%LOCALAPPDATA%\Programs\remuda\bin` (added to your user `PATH`), and the Butler
mod is installed. Set
`$env:REMUDA_INSTALL_DIR` to put Remuda elsewhere, and
`$env:REMUDA_NO_MODIFY_PATH='1'` to have the installer leave `PATH` alone and
only say so when the directory is not on it. `remuda upgrade` re-runs the
installer, so to opt out for good, set it as a user environment variable
rather than for one session. No Matrix token or config is required for this
install; the command ends by printing
`Next: remuda butler doctor`. The daemon speaks over a named pipe instead of a
unix socket, and the terminal handling is the console API instead of termios;
both live behind one seam, so there is one code path rather than two.

⚠ **What is proven on Windows, and what is not.** On main pushes, CI builds and runs the whole
suite on `windows-latest` — including tests that open real ConPTYs and drive the
shipped binary through raw mode and the Ctrl-\ detach. Nobody has yet run
`remuda attach` by hand in Windows Terminal or conhost, so the interactive
feel — resize behaviour, key handling under a real console host — is
**untested**, not merely undocumented. The TUI added in
[`docs/steps/012`](docs/steps/012-a-front-door.md) is in the same position and one step
further out: it has never been drawn on a Windows console at all. The port and
its evidence are in [`docs/steps/010-windows.md`](docs/steps/010-windows.md).

### Install or upgrade each component

Run `remuda upgrade --list` for a read-only overview of the installed CLI,
apps, and mods. The status shows which components you can install or upgrade.
The list uses the configured release channel or mod source. It also shows an
app on another channel when that app is uninstalled and the preferred channel
has no release. Choose that channel explicitly when installing it.

Run `remuda app` to see the Browser GUI and TUI, their installed versions,
the latest stable and nightly releases for this platform, and which channel
each app follows for updates. Run
`remuda mod` to see known and installed mods and the versions available
from their recorded sources. Both commands keep showing local installations
if the upstream version is unavailable.

For a desktop that only browses a remote Remuda node, install the CLI with
`REMUDA_INSTALL_COMPONENT=cli` and follow the Browser install command.

```sh
curl -fsSL https://warmblood-kr.github.io/remuda/install.sh | REMUDA_CHANNEL=nightly REMUDA_INSTALL_COMPONENT=cli sh
remuda app browser install --channel nightly
remuda browser --gui
```

```powershell
$env:REMUDA_CHANNEL='nightly'; $env:REMUDA_INSTALL_COMPONENT='cli'; irm https://warmblood-kr.github.io/remuda/install.ps1 | iex
remuda app browser install --channel nightly
remuda browser --gui
```

Open **Updates** in the desktop workspace or tray to see installed and
available versions, the running daemon, and any pending activation. The
terminal equivalent is `remuda upgrade --status`. The GUI follows its own
release channel. Use `remuda app browser rollback` to activate the previous
installed app.

On macOS and Windows, select **Start tray at login** in Updates to register the
tray for your next login. The tray highlights confirmed updates and opens the
same Updates window. Choose **Remove tray login registration** in Updates
before removing a manual installation.

Install the terminal workspace separately on macOS ARM64, Windows x64,
Linux x64, or Termux ARM64 when a TUI release is available for your channel.

```sh
remuda app tui install --channel nightly
remuda app tui upgrade
remuda app tui rollback
```

The existing `remuda`, `remuda cluster remote`, and `remuda browser HOST`
commands use the installed TUI. If it is missing, the CLI can offer to
install it before opening the workspace. Package managers can preinstall
`remuda-tui` (or `remuda-tui.exe`) beside the CLI for offline use.

To run sessions on this machine, install and start the node explicitly.

```sh
remuda daemon install
remuda daemon start
remuda daemon upgrade
```

The daemon and matching session host are installed together. An explicitly
CLI-only install keeps its CLI-only update behavior under `remuda upgrade`.
It can connect to an installed daemon after `remuda daemon start`. Butler
still uses the `remuda mod` commands.

### Channels

Two, in the shape rustup uses:

| channel | built from | version string |
|---|---|---|
| `stable` (default) | `node-vX.Y.Z`, `browser-vX.Y.Z`, or `browser-tui-vX.Y.Z` tags on a commit in `main` | `0.1.0` |
| `nightly` | changes to the component on `main` | `0.1.0-nightly.20260910120000.abc1234` |

Node, GUI, and TUI versions advance independently. A push to `main` filters
changed paths. The TUI builds when its source or shared build inputs change.
The GUI reads `browser-latest.json`, and the TUI reads `tui-latest.json`.

Nightly installs read a versioned release tag from `latest.json`; those releases
are immutable and the newest ten are retained. The rolling `nightly` release is
updated last for older installer copies, which may see a brief 404 while that
compatibility URL is being replaced.

No stable release has been published yet, so the [Install](#install) command
above already pins `REMUDA_CHANNEL` to `nightly` explicitly — the plain
one-liner without it would hit the missing `stable` default and fail. Once a
`stable` build exists, switch by passing `REMUDA_CHANNEL=stable` (sh) or
setting `$env:REMUDA_CHANNEL='stable'` (PowerShell) instead.

The chosen channel is remembered in `$XDG_DATA_HOME/remuda/channel` (on Windows
`%LOCALAPPDATA%\remuda\channel`), so
upgrading stays on the track you picked:

```sh
remuda upgrade                      # follow the channel you installed
remuda upgrade --channel stable     # switch tracks
```

`remuda upgrade` uses the existing installer and retains the combined CLI and
node upgrade for combined installs. Use `remuda doctor` to see the installed
CLI and running daemon builds.

On Unix, a node upgrade reloads the running daemon into the installed daemon
build, and `remuda reload` does the same by hand. The running daemon hands its socket and
its host-backed sessions to the new build, and those sessions keep running.
If anything goes wrong before the new daemon serves, the old one takes them
back. A reload refuses, and changes nothing, when it would lose a session:
an in-process session, or a host the new build cannot drive. It also cannot
move a daemon older than `remuda reload` itself.

```sh
remuda reload --check # would a reload keep every session? changes nothing
remuda reload         # move the daemon onto this build
remuda upgrade --no-reload   # install only; leave the daemon as it is
```

Where a reload cannot help (Windows, or the cases above), the cure is one verb,
and it takes the herd with it:

```sh
remuda stop           # list sessions and ask before ending them
remuda stop --force   # stop without prompting (-f)
```

`stop` ends both host-backed and in-process sessions. Use `remuda reload`
to keep host-backed sessions running across a daemon replacement. Older
daemons may leave host-backed sessions running after a stop.

Run `stop` from a terminal outside the target daemon's sessions. The daemon
refuses callers from its own sessions and callers whose ancestry it cannot
verify, including when `--force` is used. The caller check is advisory.

For a stuck Unix daemon, verify its PID first, then `kill -CONT PID` if it is
stopped or `kill PID` to request graceful termination. `kill -KILL PID` is a
last resort that can skip cleanup. On Windows, identify the process in Task
Manager or `Get-Process` before terminating it.
"No daemon running" means the selected endpoint is
unavailable, not proof that no process remains. Do not unlink a socket that
may belong to a live daemon. An installed Butler poller may start the daemon
again after it stops.

[`docs/steps/013`](docs/steps/013-a-daemon-that-says-which-build-it-is.md) has the incident,
and what each half does and does not cover.

Every command checks [`latest.json`](https://warmblood-kr.github.io/remuda/latest.json)
at most once a day and prints one line to stderr when you are behind. The fetch
happens in a detached child that no command waits for, so a slow or absent
network costs nothing; the cost is that a notice can arrive one run late.
`REMUDA_NO_UPDATE_CHECK=1` turns it off.

## Programmable

The daemon holds **one Lua interpreter for its whole lifetime**, so a script is
not a one-shot subprocess. It keeps state between calls and drives the same herd
the CLI drives.

```lua
-- new() answers with the name it gave the session. Pass nil for the name and
-- argv[0] supplies one, de-duplicated: claude, claude-2, claude-3.
local who = remuda.new(nil, {"claude"})
remuda.send(who, "review the diff on this branch")
print(remuda.capture(who))
```

`ls()` returns an **array** of rows, not a map — `{v, v}` is a list in Lua and
`{k = v}` is a map, and this is the first table a script author meets:

```lua
-- { [1] = row, [2] = row }.  Each row is a table with string keys.
for _, s in ipairs(remuda.ls()) do
  if s.alive and s.idle > 300 then
    remuda.send(s.name, "status?")
  end
end
```

`idle` is time since the last accepted input; `output_idle` is time since the
agent last produced output. Use the latter for a working/quiet heuristic, and
the former when measuring how long a session has been left without input.

The same herd is reachable over MCP — `new`, `ls`, `send`, `capture`,
`run_script` — so an agent can drive other agents. `attach` is deliberately
absent there: handing a real terminal to something that has none can only fail.

**The MCP server is a frame, not a fixed set.** `run_script` evaluates Lua in
that same image, and a Lua function marked exported becomes a real MCP tool —
listed with its arguments, callable — with no rebuild:

```lua
remuda.tool{
  name  = "idle_workers",
  about = "Every live session that has said nothing for a while, one per line.",
  args  = { seconds = "How idle counts as idle. Default 300." },
  run   = function(a)
    local out = {}
    for _, s in ipairs(remuda.ls()) do
      if s.alive and s.idle > (tonumber(a.seconds) or 300) then out[#out+1] = s.name end
    end
    return table.concat(out, "\n")
  end,
}
```

A word is callable and carries its own description, so the next tool is written
out of the last: `remuda.tools.idle_workers{seconds = "60"}` is a normal call
from any script. `wait_for` ships this way rather than in Rust, so the path is
exercised rather than merely present. [`docs/steps/014`](docs/steps/014-a-tool-registry.md)
has the ruling and the ceilings.

## Status

First slice. Three joints are here because they cannot be retrofitted later:

- **The agent lives behind a trait.** A scripted double and a different vendor
  are the *same* substitution, so one seam buys both. The entire test suite runs
  on a machine that has never installed a coding agent, opened a pty, or touched
  the network.
- **The clock is injected.** Nothing calls a global clock. Idle timeouts and
  interleaving are testable without sleeping.
- **Body-and-Enter cannot be split.** Not by discipline — by the shape of the
  API. There is no public raw write, and `Session` has no `resize` method at
  all, so an attaching viewer *cannot* shrink the pty out from under a running
  agent.

## Architecture

The target architecture groups sessions, workspaces, document delivery, Drive,
and cluster access by responsibility. GUI and TUI already share workspace
contracts. Some connection and rendering paths remain platform-specific, and
legacy document delivery is still supported.

[![Target architecture showing workspace entry points, session and document domains, and shared platform foundations](docs/assets/target-after-domain-layout.png)](docs/assets/target-after-domain-layout.svg)

The diagram is based on the [domain layout revision](https://github.com/warmblood-kr/remuda/commit/6cd1cba8ab9c9ae4b038d6940de5414ab738db88).

### Core boundary

```
  remuda-core: policy and orchestration. compiles to wasm32.
  -------------------- AgentProcess -----------------------
  remuda-node: actual PTYs, processes, and terminal emulation.
```

The Remuda library exposes domain paths such as `remuda::session`,
`remuda::workspace`, `remuda::document`, and `remuda::cluster`. The GUI and
terminal views use shared workspace contracts. The compiler checks the core
boundary:

```sh
cargo check -p remuda-core --target wasm32-unknown-unknown
```

That gate is real but **partial**, and the measurement is recorded in
`Cargo.toml`: it catches `std::os::unix::*` and host crates that cannot build
for wasm — the axis a pty crate sits on — and it does *not* catch a bare
`Command`, `fs`, or `Instant` call, because wasm32 ships std stubs that compile
and fail only at runtime. Closing that second axis needs a lint, not a target.

## Repository layout

| Source | Role |
|---|---|
| [`remuda-core/`](remuda-core/) | Shared domain types, request contracts, and policy |
| [`remuda-client/`](remuda-client/) | Workspace frame validation, input, inbox, document subscriptions, and local and SSH client transport |
| [`remuda-node/`](remuda-node/) | CLI, node daemon, session host, and existing native cluster and pairing adapters |
| [`remuda-browser/gpui/`](remuda-browser/gpui/) | Native Browser for macOS, Windows, and iOS |
| [`remuda-browser/android/`](remuda-browser/android/) | Android Browser app and JNI bridge |
| [`remuda-browser/tui/`](remuda-browser/tui/) | Separately buildable terminal workspace executable |

The root Cargo workspace contains Core, Client, and Node. The Browser builds
have their own manifests and lockfiles. The GPUI package produces
`remuda-gui`. GPUI and TUI still use the Node library for some operations,
including native cluster and paired connections. Android uses GPUI as its
workspace implementation and reaches those adapters through GPUI.

To build the terminal workspace separately, use
`cargo build --locked --manifest-path remuda-browser/tui/Cargo.toml`.
When `remuda-tui` is installed beside the CLI, `remuda`,
`remuda cluster remote`, and `remuda browser HOST` use it. Installations
without the companion use the existing in-process workspace. The platform
release installers currently provide that existing entry point.

Changes to the desktop Browser UI select the Browser release workflow. A
change to a shared Client or Core build input selects both release workflows.

[`specs/`](specs/) describes current behavior. [`docs/`](docs/) contains
guides and design decisions, with past development records in
[`docs/steps/`](docs/steps/). [`scripts/`](scripts/) contains build and
verification automation, and [`tools/`](tools/) contains standalone utilities.

## Build

CI runs Rust unit and integration tests on main pushes. Cross-process Butler,
hosted and compatibility integration jobs also run on main pushes. Pull requests
and merge groups retain architecture, security and installer policy gates; release
checks retain their existing triggers. Developers run tests locally before PRs.

```sh
cargo test --workspace --all-targets                          # 96 tests
cargo check -p remuda-core --target wasm32-unknown-unknown    # the boundary gate
```

## About the name

A remuda is the herd from which working horses are chosen for the day. The
name comes from American Spanish `remudar`, to exchange.

![A small herd of horses waiting in a rope corral at first light](docs/remuda.jpg)

## License

MIT. Copyright (c) 2026 Warmblood Co., Ltd.

### Development source refresh

For installed lifecycle mods, `REMUDA_RELOAD_SOURCE=1 remuda MOD COMMAND` checks
already loaded entry/helper source before dispatch and reloads changed code in
the same daemon. The default leaves an active mod alone. Refresh uses the normal
lifecycle reload transaction and preserves module state; invalid source fails the
command and corrected source is retried. Use it during idle development: reload
can cancel active mod dialogs or pending work unless the mod supplies
`source_refresh_ready(state)`. That optional lifecycle callback returns nil when
replacement is safe or a reason string to defer it before stop/registration
changes. Butler uses this guard for its active workflows. A deferred command
fails visibly and can be retried when idle. There is no background watcher;
Active modules must supply both `source_refresh_ready` and `resume`; older
activations require an explicit reload when idle before opting in.
Rust changes require rebuilding/installing the binary, and this flag does not
replace code inside an already running daemon. Explicit `remuda.reload('MOD')`
and `remuda mod upgrade MOD --reload` remain available.

Lifecycle modules with a cached `start` may declare `resume(state)`. After a
failed replacement, core restores the previous registrations and calls its
`resume` instead of clearing them and rerunning `start`. This callback reopens
resources released by `stop` using the previous in-memory implementation; it
must not duplicate registrations or read the replacement's broken source. It
also runs for a previous commands-only activation. Without it, rollback keeps
the existing clear-and-restart behavior. A failed resume leaves the mod inactive
and reports the recovery error. Butler uses resume to reinstall its input gate.
