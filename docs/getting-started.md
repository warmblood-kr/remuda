---
layout: site-doc
title: Getting started
description: Open a Remuda workspace on this machine, connect over SSH, and share a document or handoff.
---

# Getting started

Start a persistent agent session on this machine or reconnect to an
existing host over SSH.

<nav class="doc-jumps" aria-label="On this page">
  <a href="#start-on-this-machine">Run here</a>
  <a href="#connect-to-an-existing-host">Connect over SSH</a>
  <a href="#connect-another-node">Join a cluster</a>
  <a href="#share-files-and-hand-off-work">Share and hand off</a>
  <a href="#install-or-update-components">Updates</a>
</nav>

## Start on this machine

If Remuda is installed, run `remuda gui` to open Browser or `remuda` for
the terminal workspace.

For a fresh install, use the nightly. Browser is available on Apple silicon
macOS and x64 Windows. The terminal workspace also runs on x64 Linux.

### macOS or Linux

```sh
curl -fsSL https://warmblood-kr.github.io/remuda/install.sh | REMUDA_CHANNEL=nightly sh
```

### Windows PowerShell

```powershell
$env:REMUDA_CHANNEL='nightly'
irm https://warmblood-kr.github.io/remuda/install.ps1 | iex
```

With your coding agent already installed, start a session with
`remuda run claude` or `remuda run codex`. Detach with `Ctrl-\`.
Select the session in the workspace or run `remuda attach NAME` to return to it.

## Connect to an existing host

Run `remuda browser --gui HOST` on your desktop or `remuda browser HOST`
in a terminal. Replace `HOST` with the SSH host or alias of a machine running
Remuda. The sessions keep running on that machine.

See the [Browser guide](https://github.com/warmblood-kr/remuda/blob/main/remuda-browser/gpui/README.md)
for connection details, the [client-only setup](reference.html#install-or-upgrade-each-component)
for a device that connects to other nodes, or the
[paired Browser guide](operator-browser.html) for iPad and Android.

## Connect another node

Cluster nodes can keep copies of Drive files and let authorized peers
reach the Inbox on its owning node. For setup, follow
[the steps to add another Remuda node](cluster-and-matrix.html#5-add-your-second-and-third-machines).
See [how peers reach a session owner’s Inbox](operator-browser.html#open-a-session-owners-inbox-from-another-cluster-node)
for access and version requirements.

## Share files and hand off work

Use the same `remuda:///` address at the terminal, in a shared skill, and
in Browser. In the [example release](index.html#release-example), the Atlas
team puts an HTML preview on Drive.

```sh
remuda drive put release-preview.html remuda:///atlas/release-preview.html
```

Open the file in Browser's **Drive** tab. Copy its address into a
conversation so the recipient can open the same document if they have
access to it. A release skill can live in Drive as a Markdown file that
agents read for instructions.

Browser Chat opens threads and sends replies to the Inbox that owns them.
Install Butler to delegate work or send handoffs between agent sessions.

```sh
remuda mod install warmblood-kr/remuda-butler
remuda butler --agent codex
```

See [Drive commands](vfs.html), [the Butler guide](https://warmblood-kr.github.io/remuda-butler/),
or [the walkthrough for Matrix and multiple nodes](cluster-and-matrix.html).

## Install or update components

Open **Updates** in Browser, or use `remuda upgrade --list` to see installed
and available versions. Use `remuda upgrade --status` to check the current
installation and daemon. The [component reference](reference.html#install-or-upgrade-each-component)
covers CLI, daemon, Browser, TUI, and mod updates.

For scripting and extension setup, see [Lua mods](lua.html).
