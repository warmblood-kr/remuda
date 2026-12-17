# Operator Browser standby

A paired iPad can use a second gateway to reach the same cluster sessions. The iPad keeps its device key in Keychain. For terminal access, the active gateway verifies the session instance before submitting each new input. An unconfirmed write stays unconfirmed so the user can inspect the terminal before choosing to submit again.

## Configure a standby

1. Admit the issuer and standby as cluster nodes. Verify that both can reach your session nodes and that the iPad can reach both gateway addresses.
2. On the standby, place the issuer's raw 32-byte Noise public key in `operator-grant-writer` in the cluster state directory. Use a private file (mode 0600 on Unix). Only the pinned, currently admitted issuer can update operator leases there.
3. On the issuer, run `remuda cluster invite --standby NODE`. Add `--terminal` for terminal input and Drive access. Add `--documents` for relayed Open Document requests. Paste the invitation or scan its QR with the iPad. The app reports the standby ready after that gateway acknowledges the lease.
4. To allow Open Document delivery from a source node via the gateways, place a JSON array of those gateway fingerprints in the source node's private `operator-document-gateways.json` file in cluster state. This grants those admitted gateways authority to relay a document-scoped device identity to that source. Retain the source's Drive and session workdir policies.

The paired workspace uses one connection for the session list, terminal and
Drive. Selection binds the node and session instance while the gateway route
can change. The device supplies its credential through a platform adapter.

The standby renews its lease through the issuer while the app is connected. Each lease is valid for at most five minutes. When the issuer stays down beyond expiry, the standby denies access until a fresh lease is available. Run `remuda cluster revoke-operator CLIENT_PUBLIC_KEY` on the issuer with the device's Base64 public key. If the standby is offline, the issuer records the revocation immediately. Retry the command to deliver the same revocation to the standby when it returns.

Legacy client invitations keep their existing permissions. Use an operator invitation to enroll a device for standby access.

## Drive access and uploads

A paired device with terminal input permission can list, read, and upload in
the cluster's `remuda:///` Drive. This includes an Owner invite from the tray,
a terminal-enabled client invite, and an operator standby lease with terminal
input. The setting `ipad-drive.json` applies only to source-side Open Document
relay. To remove a paired device's Drive access, revoke its pairing or terminal
input permission.

In the GUI, open **Drive**, select the destination folder, and click **Upload
file to Drive**. In the TUI cluster view, press `d` for Drive, select the
destination, press `u`, and type or paste a local file path. In an SSH workspace,
use `F6` to switch to the cluster view. Without a selection the upload goes to the root. Selecting a file uses its parent directory.
Uploads use the existing 64 MiB Drive limit and preserve any existing file with
the same name.

For the macOS and Windows workspace over local or SSH connections, see the
[desktop and Document Browser guide](https://github.com/warmblood-kr/remuda/blob/main/remuda-browser/gui/README.md).

## Open a session owner's inbox from another cluster node

Currently admitted cluster nodes have read and write access to another node's
operator inbox by default. From Home's Open Remuda, select a session on M2 and
open Conversation. Home discovers its inbox over the authenticated cluster
connection. Existing messages remain in M2's inbox. Both nodes need the daemon
version that supports native discovery, and Home needs the corresponding Browser.

Run these commands on the node that owns the inbox.

- `remuda cluster inbox revoke home-desktop` disables access for that peer.
- `remuda cluster inbox grant home-desktop` restores access for that peer.
- `remuda cluster inbox off` disables access for all native peers.
- `remuda cluster inbox on` restores the default and keeps any individual denials.

The local operator and paired operator devices retain their own access.

## Node-owned operator conversations across several inboxes

In this example, iPad and Android use Owner pairings issued by M2, the
counterpart session runs on M1, and the same operator uses **Open Remuda** on
the admitted home node. Once the mailbox routes below are in place, new direct
conversations with that session start on M1 by default. Existing conversations
stay at their original inbox and can be opened or continued there. Group mail
keeps its existing route.

Upgrade Node on each participating machine before adding the new grant keys.
Use an updated Browser to see both storage locations. M1 and M2 need Butler
with SQLite inboxes and their own configured operator mailbox IDs. Keep the
existing IDs, particularly the M2 ID that owns the operator's earlier history.
For an empty test node, set `REMUDA_BUTLER_OPERATOR_MAILBOX_ID` to a distinct
canonical ULID in the daemon environment before starting it.

With an Owner pairing, the gateway can open another admitted node's operator
inbox through the same policy used by admitted desktop nodes. The destination
can still turn off member inbox access or revoke access for the gateway.

Use the following settings for device-specific mailbox assignments, restricted
relay pairings, or to combine a desktop's previous inbox with the session
owner's history. Merge them into the existing private
`remuda/cluster/operator-inbox.json` under each daemon account's state root.
On Unix the state root is `$XDG_STATE_HOME` or `~/.local/state` and the file
uses mode 0600. On Windows it is `%LOCALAPPDATA%` or the profile's
`AppData\Local`, with owner-only access. Use full, verified `SHA256:…` values
for node and paired-device fingerprints. Existing route and mailbox entries
can stay in the same file.

| Order | Node | Settings |
| --- | --- | --- |
| 1 | M1 | Set `mailboxes[DEVICE]` to `{"mailbox_id":"M1_MAILBOX_ID","gateways":["M2_FINGERPRINT"]}` for each paired device that should have access. |
| 2 | M2 | Add `M1_FINGERPRINT` to `destinations[DEVICE]` for each of the two already paired devices. |
| 3 | Home | Include M1 and M2 in `native_destinations` and set `native_legacy_home` to `M2_FINGERPRINT`. |

A device's explicit `destinations` entry takes precedence over the Owner
default. An empty array keeps that device on its gateway's own inbox.

The default applies when `prefer_node_inbox` is omitted on M2 and home.
An existing explicit `false` continues to opt out. Select an M1 session with
known M2 history on both clients and check that the earlier thread appears and
that neither client reports an unavailable source. The M1 source may be empty
before the first message. Sessions without an authorized destination route
continue to use the existing inbox.

For acceptance, start a new conversation with an M1 session from the iPad via
M2. Open that same thread in Open Remuda on home after the session replies,
send a follow-up, and confirm the same conversation and read state on Android.
Then open a preexisting M2 thread from both entry points and confirm that
replies still go to M2.

To roll back the new-thread default, set `prefer_node_inbox` to `false` on
M2 and home. Keep the grants and mailbox IDs so already-created M1 threads
remain available. A new send checks the current default before its first
write. If acknowledgement is lost, retry uses the original inbox and request
ID.

## Conversation attachments

Open Remuda on a cluster desktop can paste an image into the conversation
composer or attach a file with the paperclip. The selected file is copied
to the cluster Drive when attached. In a multi-node cluster, another node must
confirm it can read the file before the draft shows the attachment. If the
check fails, you can attach the file again once the nodes can communicate.
The recipient can open its Drive link and use Download,
including for files that have no preview.

Attachments are limited to 16 MiB per file. The Drive URL includes the content
SHA-256, and the store checks the digest before accepting a reference to different
bytes. Conversation Markdown uses the same HTML rendering rules as documents.
Inline thumbnails fetch only explicit Drive URLs through the current reader's
permissions.

A local terminal accepts images through the terminal editor's paste action.
For a remote session from Open Remuda on a cluster node, the paste creates a
Drive link and adds it to the same line draft.

## Review the evidence behind a decision

Open the reviewed Drive file in Browser and select **Copy decision evidence**
in the document tab bar. Paste the copied line at the start of an Inbox
message or reply, then add the decision beneath it. The line records the
Drive URI and the SHA-256 of the original bytes you opened. If the document
has an anchor, add it after the digest as `#anchor`.

Select **Review evidence** in the conversation or press `d` on the open
message in TUI. The reader checks the recorded revision before presenting the
document. If the bytes have changed, the original decision remains readable.
Use **Back** or Esc to return to the decision. Ordinary Drive links continue
to open the current file. The digest covers the document bytes. Separately
loaded assets have their own Drive permissions and revisions.

To identify a follow-up, reply directly to the decision with
`Remuda-Next-Action` on the first line and the action below it. Browser lists
visible next actions on the decision. In TUI, press `a` for a single visible
action or select the relevant reply in the thread. Inbox and Drive access are
checked independently.

## Shared workspace architecture

A cluster node and a paired Browser client are two entry points to the same
workspace. An entry point establishes identity, authorized operations, and
reachable routes. The paired client has its own identity and can use the
workspace without a local daemon.

- **Model and commands.** Use the same session instances, terminal snapshots,
  input semantics, Drive entries, open-document events, and typed failures.
  Enforce authority where an operation runs.
- **Workspace controller.** Own selection, refresh, input, subscriptions, and
  reconnect behavior once. Compose it with a local-daemon, cluster-node, or
  paired-client connector. Keep session identity stable through route changes,
  and preserve the outcome of an unconfirmed write.
- **Views.** TUI and GUI render the same workspace state and dispatch the same
  commands. Compose view components for available space, including tablet and
  phone layouts. Compose OS-specific adapters for Keychain and other credential
  storage, clipboard, text input, dictation, and system UI.
- **Transport.** Use the same snapshot payload and bounded response contract
  across connectors. Keep legacy protocol compatibility in the transport layer
  and surface transport failures through the controller.

After enrollment, the paired client and cluster nodes use the same authenticated
cluster transport. A paired session-file transfer selects the current approved
gateway for each chunk and keeps its source node, session instance, and file
revision pinned for the whole read. The transport negotiates bounded chunked
responses up to 4 MiB and accepts legacy single-message replies. Invitation
redemption still uses the legacy exchange. An older gateway can return the
latest paired snapshot while an updated gateway also supports styled
scrollback for the selected instance. These fallbacks serve
peers without the corresponding feature. Retire each fallback once the minimum
supported gateway handles that exchange and the oldest-peer fixture is updated.

`remuda browser [USER@]HOST` opens the session TUI on the client and uses
OpenSSH to reach the gateway daemon. Add `--gui` to use the same SSH transport
with the graphical workspace. Both use OpenSSH configuration with a previously
verified host key and noninteractive authentication. On a clustered gateway,
press `F6` or `c` in the CLI to open the cluster tree and browse admitted
peers over the same connection. A server that explicitly reports a missing
workspace helper opens the legacy remote terminal.

GUI, single-node TUI, and cluster TUI share refresh scheduling and response
validation. The views choose their own refresh intervals and presentation,
and the connectors handle transport-specific retries and deadlines. A failed
catalog request keeps the last rows visible and withdraws their authority for
session actions. An obsolete response cannot update a replaced node or a
superseded preview. Only an authenticated, unfiltered session List can establish
the exact remote instance for a cluster TUI action. Terminal Sync can keep a
visible frame current while its catalog evidence ages separately.

One SSH TUI window keeps its gateway Open Document registration when it enters
and leaves the cluster tree. The cluster tree enables admitted-peer discovery.
Distinct windows have separate registrations and report a displayed document
after it is visible. A composed remote line keeps its draft until delivery
is acknowledged, with separate outcomes for a refusal before write and a
write whose outcome remains uncertain.

An operator can use `remuda butler team link MEMBER LEADER@NODE` on the member's
node with an updated Butler and Remuda core. Butler verifies the leader through
the authenticated peer catalog and publishes the exact node, session, and
instance as advisory display metadata. The GUI and cluster TUI show it when
their catalogs confirm the current member and leader. Mail, approval, and
lifecycle still use the existing local team relation. Use `remuda butler team clear MEMBER`
to remove the displayed reference.
