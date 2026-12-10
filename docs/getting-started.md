---
layout: site-doc
title: Getting started
description: Open a Remuda workspace on this machine, connect over SSH, and share a document or handoff.
---

# Getting started

Keep agent sessions running and return to their terminals when you need them.
Start here, connect to an existing host, or add Butler when you want help
coordinating agents.

- [Start on this machine](#start-on-this-machine)
- [Connect to an existing host](#connect-to-an-existing-host)
- [Share files and hand off work](#share-files-and-hand-off-work)
- [Install or update components](#install-or-update-components)

## Start on this machine

Install the nightly. Browser is available on Apple silicon macOS and x64
Windows. The terminal workspace also runs on x64 Linux.

### macOS or Linux

```sh
curl -fsSL https://warmblood-kr.github.io/remuda/install.sh | REMUDA_CHANNEL=nightly sh
```

### Windows PowerShell

```powershell
$env:REMUDA_CHANNEL='nightly'
irm https://warmblood-kr.github.io/remuda/install.ps1 | iex
```

Run `remuda gui` to open Browser or `remuda` to open the terminal workspace.
With your coding agent already installed, start a session with
`remuda run claude` or `remuda run codex`. Detach with `Ctrl-\\`.
Select the session in the workspace or run `remuda attach NAME` to return to it.

## Connect to an existing host

Run `remuda browser --gui HOST` on your desktop or `remuda browser HOST`
in a terminal. Replace `HOST` with the SSH host or alias of a machine running
Remuda. The sessions keep running on that machine.

See the [Browser guide](https://github.com/warmblood-kr/remuda/blob/main/remuda-browser/gpui/README.md)
for connection details, the [client-only setup](reference.html#install-or-upgrade-each-component)
for a device that connects to other nodes, or the
[paired Browser guide](operator-browser.html) for iPad and Android.

## Share files and hand off work

A cluster gives Drive places to keep copies of published files. If you
already have a Drive, use the same `remuda:///` address at the terminal,
in a shared skill, and in Browser. For example, put a release preview in Drive.

```sh
remuda drive put release-preview.html remuda:///atlas/release-preview.html
```

Open the file in Browser's **Drive** tab. Copy its address into a
conversation so the recipient can open the same document if they have
access to it. A release skill can live in Drive as a Markdown file that
agents read for instructions.

Chat shows messages and replies from the Remuda Inbox. Install Butler
when you want it to delegate work or send handoffs between agent sessions.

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
