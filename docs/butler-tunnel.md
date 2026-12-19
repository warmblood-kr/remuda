# Connect Butler to ChatGPT

A private Secure MCP Tunnel connects ChatGPT to one Remuda node. The node
runs the official OpenAI tunnel client and an explicit Butler stdio profile.
ChatGPT can check the selected node's Butler, submit a request to its inbox,
and read or follow up on the task's thread. Butler can then coordinate with
the cluster using its existing workflow. The response `accepted` confirms
that the inbox saved the request. A report is a direct reply Butler sent to
the operator on that task. It can contain progress, a result, or a blocker.
Ask for the commit or artifact and the checks Butler ran.

## Connect a node

1. Use one dedicated Butler on the node that owns its operator inbox. For
   the pilot, run it under a separate development account or in a disposable
   VM with access limited to the approved workspace. Start Remuda and Butler
   there with the scoped task inbox from a current Butler package. Install the full
   [OpenAI tunnel-client](https://github.com/openai/tunnel-client/releases/latest)
   on the node's PATH.
2. Create a private tunnel in [OpenAI Platform](https://platform.openai.com/settings/organization/tunnels)
   and associate it with your ChatGPT workspace. The identity running the
   client needs Tunnels Read and Use.
3. On the node, open a shell outside any managed Remuda session and run:

   ```sh
   remuda butler tunnel init tunnel_YOUR_ID
   remuda butler tunnel doctor
   remuda butler tunnel run
   ```

   Set the restricted runtime key in `CONTROL_PLANE_API_KEY` locally before
   running doctor and run. The generated profile stores a reference to this
   variable. Keep the foreground process running while using ChatGPT. To
   reach a named Remuda daemon, add `-s NAME` before `butler` for all three commands.

4. On [ChatGPT Plugins](https://chatgpt.com/#settings/Connectors), choose
   **Add custom MCP server**, select **Tunnel**, and select the same tunnel
   ID. Share access only with the intended operator. Remove the plugin's
   workspace access or stop the tunnel to revoke access. The tunnel uses the
   local operator's authority on the dedicated node.

## Verify Chat and Dot

In a chat with the plugin, ask it to check Butler readiness and submit a
small task in the approved workspace. Keep the returned message ID with the
workspace ID. Close and reopen the chat, then ask for Butler's report and
the evidence on the original task. Follow up there with the next small
improvement. On an unconfirmed write, keep the same workspace ID, request
ID, Butler instance and text when retrying. If the workspace changed, reopen
the original connection. A confirmed receipt remains valid after a
disconnect or daemon restart.

Refresh tool discovery after upgrading the profile. The four tool names
remain the same. Task reads and writes now require the `workspace_id`
returned by status. Tasks from earlier profiles remain readable in Remuda
Chat, where their original mail was stored.

Then check the plugin from your Dot and try the same flow on mobile. Dot
plugin access depends on the account and surface. Check live calls separately
from typed or dictated messages. See
[using apps with Dot](https://learn.chatgpt.com/docs/dots/computers-and-apps)
and [Secure MCP Tunnel](https://developers.openai.com/api/docs/guides/secure-mcp-tunnels).

The profile exposes status, task submission, task threads and follow-ups to
Butler. Task history reads leave the human operator's read state alone. The
launcher selects the local daemon and Butler session. Internal messages
and native operator conversations stay in Remuda Chat. Terminal capture,
arbitrary session input, approvals, filesystem access and raw Lua are outside
this profile. Open a `remuda:///` result in the Remuda document viewer.

## Connect a Remuda workspace

The workspace MCP adapter uses the same session, conversation, and Drive
operations as Remuda Browser. Start one process per approved profile with
`remuda -s NAME mcp --workspace /absolute/path/profile.json`. Keep the
`--butler` profile for connections that only need to request Butler tasks.

The profile's `access` is either `read` (the default) or `write`. A read
process rejects direct write calls. A write process also accepts terminal
lines, conversation writes, and configured Drive uploads and session
launches. For example, a read profile for a specific project can contain:

```json
{
  "access": "read",
  "sessions": ["project-agent"],
  "drive_root": "projects/example"
}
```

Specify `peers` as an array of exact admitted node fingerprints to include
other nodes. Omit it for the local node only. An omitted `sessions` list
includes all sessions on approved nodes. Omitting `drive_root` disables
Drive tools. For local starts, a write profile can set
`"launch": {"reviewer": ["/absolute/path/to/agent"]}`. The caller picks a
configured launch key and a session name. Drive writes create files without
overwriting.

The authenticated launcher selects the profile before any MCP messages are
accepted. The HTTP adapter can expose one OAuth resource and derive individual
tool scopes from the trusted catalog. Its workspace scope includes reads and
additive operations, such as creating a Drive document without overwriting.
Session starts, terminal input, and conversation sends require its control
scope. Treat profile files and the launcher as operator configuration.
Callers use the exact node and instance ID from the session list. Retain the
mailbox for replies and reuse the original request ID with the same arguments
if an input or conversation write is retried. The terminal service enforces
per-session remote input opt-outs for both local and peer sessions.

## Publish workspace MCP on localhost

Run the configured HTTP publisher from the Remuda CLI:

```sh
remuda -s NAME cluster publish mcp --check
remuda -s NAME cluster publish mcp
```

Install `remuda-butler-http` from Remuda Tunnel beside `remuda` or on
`PATH`. Use `--adapter /absolute/path/remuda-butler-http` to select it
explicitly. The command reads `mcp-publish.json` from Remuda's user config
directory, or takes `--config FILE`. The manifest pins the selected
daemon and the two workspace profiles. On Unix the default directory is
`$XDG_CONFIG_HOME/remuda` or `~/.config/remuda`.

The server runs in the foreground and binds only to loopback. See the
[Remuda Tunnel publication guide](https://github.com/warmblood-kr/remuda-tunnel#publish-workspace-mcp-on-localhost)
for the manifest, credential files and how an HTTPS proxy reaches it.

### Choose permissions at publication time

By default the workspace and control scopes remain separate. To let
authenticated workspace callers use every operation in the configured
publication, explicitly start it with:

```sh
remuda -s NAME cluster publish mcp --allow-published-tools --deny-tools workspace_terminal_send
```

Omit `--deny-tools` to allow the entire published profile, or pass a
comma-separated list. Denied tools are hidden and cannot be called by name,
even by a client with control scope. `workspace_sessions` is required by the
current HTTP publisher for its daemon readiness check. Run the same command
with `--check` before restarting a live publication.

This is a publication-wide decision, not a user or group role. Every
authenticated client admitted to this publication with workspace scope gains
access to its non-denied write operations. OAuth, the loopback binding, peer
and session restrictions, launch presets, Drive root, and terminal input
opt-outs are unchanged. Mutation hints remain visible to MCP clients, so
clients can apply their own confirmation policies. Do not use this mode for a
publication shared with callers that must remain read-only.
