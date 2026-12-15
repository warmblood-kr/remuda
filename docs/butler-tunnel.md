# Connect Butler to ChatGPT

A private Secure MCP Tunnel connects ChatGPT to one Remuda node. The node
runs the official OpenAI tunnel client and an explicit Butler stdio profile.
ChatGPT can check the selected node's Butler, submit a request to its inbox,
and read or follow up on the task's thread. Butler can then coordinate with
the cluster using its existing workflow. The response `accepted` confirms
that the inbox saved the request. A Butler reply confirms progress or results.

## Connect a node

1. Start Remuda and Butler on the cluster node you want to use. Its local
   operator inbox must be configured. Install the full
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
   ID. Keep the plugin private to the intended operator. The configured
   endpoint acts through that node's operator inbox.

## Verify Chat and Dot

In a chat with the plugin, ask it to check Butler's status, then ask it to send
“Please report the current Remuda node status.” Confirm the returned message ID
in Remuda Chat. Ask it to open the same request after Butler replies. If a send
times out, retry with the same request ID, Butler instance and message text.

Then check the plugin from your Dot and try the same flow on mobile. Dot
plugin access depends on the account and surface. Check live calls separately
from typed or dictated messages. See
[using apps with Dot](https://learn.chatgpt.com/docs/dots/computers-and-apps)
and [Secure MCP Tunnel](https://developers.openai.com/api/docs/guides/secure-mcp-tunnels).

The profile exposes status, task submission, task threads and follow-ups to
Butler. Task history reads leave the human operator's read state alone. The
local node and Butler session are selected by the launcher. Terminal capture,
arbitrary session input, approvals, filesystem access and raw Lua are outside
this profile. Open a `remuda:///` result in the Remuda document viewer.
