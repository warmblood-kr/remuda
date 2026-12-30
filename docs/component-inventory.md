---
title: Remuda component inventory
---

# Remuda component inventory

Remuda runs existing terminal agents and connects their sessions across nodes. Browser presents that workspace to people. Butler coordinates work, roles, messages and handoffs inside a Node's Lua runtime. This inventory follows the implementation and links to entry points that can be checked when a boundary moves.

## Repositories and executables

| Component | Responsibility | Source entry |
| --- | --- | --- |
| Core library | Defines protocol messages, workspace requests, domain types and host-independent policy. | [remuda-core](../remuda-core/src/lib.rs), [workspace contracts](../remuda-core/src/workspace) |
| Client Core library | Implements shared client operations and projections for catalog, Inbox, attention, document delivery and terminal interaction. Contains client IPC and SSH support. | [remuda-client-core](../remuda-client-core/src/lib.rs), [Inbox](../remuda-client-core/src/inbox.rs), [documents](../remuda-client-core/src/document.rs) |
| Node CLI | Parses and dispatches commands, connects to the daemon, and enters the appropriate installed workspace or launcher. | [remuda executable](../remuda-node/src/bin/remuda.rs), [CLI](../remuda-node/src/cli.rs) |
| Node daemon | Serves a node's local endpoint, coordinates sessions and hosts Lua, peer requests and operator capabilities. | [remuda-daemon executable](../remuda-node/src/bin/remuda-daemon.rs), [daemon](../remuda-node/src/daemon.rs) |
| Session host | Owns a hosted session's PTY and child lifetime. The daemon's session service manages the session reference and routes operations to its host. | [remuda-session-host executable](../remuda-node/src/bin/remuda-session-host.rs), [host](../remuda-node/src/session/host), [session service](../remuda-node/src/session/service.rs) |
| Browser GUI and platform shells | Present sessions, terminal, Chat and documents through shared GPUI workspace code. macOS, Windows, iOS and Android provide platform integration under the GUI source tree. | [GUI source](https://github.com/warmblood-kr/remuda-browser/tree/f78979f1f88447d713b91eef1ba890b16d6ab924/remuda-browser/gui), [workspace](https://github.com/warmblood-kr/remuda-browser/blob/f78979f1f88447d713b91eef1ba890b16d6ab924/remuda-browser/gui/src/workspace.rs) |
| Browser TUI | Provides a terminal workspace with local daemon, cluster and SSH entry points. Browser owns the standalone terminal view. The Node CLI still carries its legacy fallback during the release transition. | [remuda-tui entry](https://github.com/warmblood-kr/remuda-browser/blob/f78979f1f88447d713b91eef1ba890b16d6ab924/remuda-browser/tui/src/main.rs), [TUI implementation](https://github.com/warmblood-kr/remuda-browser/tree/f78979f1f88447d713b91eef1ba890b16d6ab924/remuda-browser/tui/src/workspace/tui) |
| Butler package | Runs in the daemon's Lua image. Tracks agent sessions and coordinates Inbox/Chat, workspaces for tasks, teams and recovery policy. | [package entry](https://github.com/warmblood-kr/remuda-butler/blob/ef09f858afb279cb3671ff0106e26b394a1ef892/packages/butler/init.lua), [task spaces](https://github.com/warmblood-kr/remuda-butler/blob/ef09f858afb279cb3671ff0106e26b394a1ef892/docs/task-spaces.md) |

The Node repository builds Core, Client Core and Node in its root Cargo workspace. During Browser extraction, the standalone Browser manifests and lockfiles pin the Node revision. Browser uses Node contracts for IPC and SSH and the retained Tray integration during the release transition. Check the standalone Browser manifests and workflow before mapping a file to a published artifact. [Browser build notes](https://github.com/warmblood-kr/remuda-browser/blob/f78979f1f88447d713b91eef1ba890b16d6ab924/README.md)

## Runtime boundaries

| Responsibility | Where decisions and data live | Source entry |
| --- | --- | --- |
| Terminal I/O | The session host owns the running child and PTY for a hosted session. Node manages attach, input, screen snapshots and terminal events. Views consume terminal state and send operations through the client interface. | [session host and ports](../remuda-node/src/session), [terminal](../remuda-node/src/terminal.rs), [client terminal input](../remuda-client-core/src/input.rs) |
| Lua extension surface | The daemon loads Lua and provides APIs for sessions, events, cluster, Drive, database and workspace tools. Butler uses those APIs to implement workflow and composes operations that the Rust node validates and routes. | [Lua image](../remuda-node/src/script/image.rs), [package host](../remuda-node/src/script/packages.rs), [Lua workspace Inbox binding](../remuda-node/src/script/workspace_inbox.rs) |
| Peer membership and transport | Admitted node identities, peer RPC, and paired operator routes are managed on Node. Local IPC, pairing/gateway and SSH are distinct ways to reach a workspace; the supported operations depend on the connection. | [cluster membership](../remuda-node/src/cluster/membership.rs), [cluster transport](../remuda-node/src/cluster/transport.rs), [operator workspace Inbox dispatch](../remuda-node/src/cluster/operator/workspace_inbox.rs), [paired Browser](operator-browser.md) |
| Inbox and Chat | The Inbox on the authorized storage node owns the records, read state and receipt behavior. Butler composes workspace History per source; Client Core decodes that result and retains source identity for detail and actions. | [workspace composition](https://github.com/warmblood-kr/remuda-butler/blob/ef09f858afb279cb3671ff0106e26b394a1ef892/packages/butler/workspace_inbox.lua), [operator mail](https://github.com/warmblood-kr/remuda-butler/blob/ef09f858afb279cb3671ff0106e26b394a1ef892/packages/butler/operator_mail.lua), [SQLite store](https://github.com/warmblood-kr/remuda-butler/blob/ef09f858afb279cb3671ff0106e26b394a1ef892/packages/butler/inbox_sqlite_simple.lua) |
| Task, role and execution | Butler records work and decisions, binds roles to particular session instances, and prepares context for a role to continue. The role and the running process have separate lifetimes. | [task journal](https://github.com/warmblood-kr/remuda-butler/blob/ef09f858afb279cb3671ff0106e26b394a1ef892/packages/butler/task_journal.lua), [team](https://github.com/warmblood-kr/remuda-butler/blob/ef09f858afb279cb3671ff0106e26b394a1ef892/packages/butler/task_team.lua), [execution](https://github.com/warmblood-kr/remuda-butler/blob/ef09f858afb279cb3671ff0106e26b394a1ef892/packages/butler/task_execution.lua) |
| Cluster Drive | Peers exchange file index changes and retrieve missing blobs. Drive exposes shared file addresses. Inbox and task records have their own storage and authorization. | [Drive](../remuda-node/src/drive.rs), [replication](../remuda-node/src/drive/replication.rs), [user reference](vfs.md) |
| Document open | The originating node and request identify the event. The client handles presentation and acknowledges the origin after presenting the document. | [document domain](../remuda-node/src/document.rs), [client delivery](../remuda-client-core/src/document.rs) |
| External MCP and Tray | Cluster MCP publication exposes an authenticated workspace profile through an HTTP transport. Tray provides desktop entry and install/upgrade controls for the current installation. | [MCP publication](butler-tunnel.md), [MCP runtime](../remuda-node/src/script/mcp.rs), [Tray controller](../remuda-node/src/workspace/desktop_tray.rs), [distribution](../remuda-node/src/distribution.rs) |

For an example crossing these boundaries, opening one Chat thread in Browser
uses the thread's source and ID to make a request. Node checks the request's
operator scope and dispatches to the matching Inbox. Butler queries that
mailbox and applies the operation's read behavior there. Opening an artifact
from the same thread follows the file's own Drive and document delivery path.
This lets separate representations refer to the same work without requiring
each reader to own the session, Inbox database or artifact storage.

## Updating the inventory

This snapshot was checked on 2026-12-28 against Node `e80e53c6c184`,
Browser `f78979f1f884` and Butler `ef09f858afb2`. Node links are
checkout-relative. Browser and Butler links are pinned to the inspected
source. Update the relevant row and references when a crate, process or
ownership boundary moves. Record proposed topology, deployment and recovery
behavior in the [design notes](design.md).
