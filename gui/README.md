# Remuda GUI

On Apple silicon macOS and x64 Windows, the [nightly installer](../README.md#install-the-browser-nightly)
installs the CLI and the matching native GUI together. Run
`remuda browser --gui HOST` with an SSH host or alias for a machine running Remuda.
The native Browser opens the shared Remuda workspace with the SSH host's
sessions and can receive
[VFS document-open requests](../README.md#open-a-vfs-document-for-a-browser-reader).
Browser mode does not need a local daemon or cluster membership. Hosts with
older Remuda versions and SSH logins that need an interactive prompt use the
terminal-based connection.

## Local session prototype

From the repository root, run the standalone GPUI prototype:

```sh
cargo run --locked --manifest-path gui/Cargo.toml
```

The GUI reads sessions from the existing default local daemon. It also lists
known cluster nodes; select an admitted peer to see its sessions, then select
an available session with a known instance ID to see a read-only terminal
snapshot with its original colors. Local-only use does not require cluster
initialization. Remote access uses the existing cluster membership and
authenticated peer transport. Session icons and Butler details use the same
display snapshot as the cluster TUI when the node supplies it.

In the session tree, **Enter** on a session or the **Compose** button opens
local line input. **Enter** in the editor submits the draft as one operation.
**Shift+Enter** inserts a newline. **Esc** closes the editor. Use **K** in the
tree for direct keyboard input. **Detach** or **Ctrl+\** closes input and
leaves the session running. While input is active, the terminal follows the
visible panel size when the local daemon or peer permits resizing.

The mouse wheel scrolls the session's history. While input is active on a
local session whose program asked for mouse reports, such as a full-screen
agent, the wheel goes to that program instead, as it does in `remuda attach`.
Sessions on a peer or over SSH keep scrolling history.

The **Theme** button next to **Find /** cycles System, Light and Dark and
applies at once. Light turns the terminal and document side light gray and
keeps the session and Browser sidebars dark. System follows the OS light or
dark appearance. The choice is saved in `$XDG_STATE_HOME/remuda/gui-theme`
(else `~/.local/state/remuda/gui-theme`, or `%LOCALAPPDATA%\remuda\gui-theme`
on Windows) and restored on the next launch; a missing or unreadable file
means System. The document reader keeps its light page in both themes.

Use `remuda gui` on macOS or Windows to open this view. With a configured
cluster, expand an admitted node to browse its sessions. Each node folds
independently, and folding leaves the open snapshot in place. Use Up and Down
to move within the tree and Left and Right to fold and unfold. Use **/** to
find nodes or sessions, **!** for attention rows, and **?** for keyboard help.
Drag the divider on wide windows. Narrow windows place the session below the
tree. Offline peers retain their last known screen and show its age.

## Browser Drive and document opens

**Open Remuda** and **Open Browser** have **Sessions** and **Drive** in their
sidebar. Open Remuda uses the local account’s VFS access without a Browser
credential. Open Browser needs a Browser credential for Drive and document
delivery. The SSH connection supplies the authenticated host’s sessions, and
the Browser credential supplies the configured document route.

Use **Side by side** in a wide window and drag the boundary to resize the
terminal and document. A narrow window uses **Terminal** and **Document** tabs.
An incoming document can open beside terminal input. In narrow mode, recent
terminal input keeps the terminal selected and marks the document tab.

Drive and Butler requests open documents in the same tab list. Opening the
same URI selects its existing tab. Closing the active tab releases its
resources and selects a neighboring tab when one remains. Markdown, PNG,
JPEG, GIF (first frame), and WebP use the reader. HTML uses native WebView by
default on macOS and Windows, including self-contained CSS and JavaScript.
Select **Reader** for the static view. Relative resources use the document's
VFS read authorization. Large images in the reader can be zoomed and scrolled.

### Provisioning the Browser route

The Browser service is opt-in. Configure `REMUDA_BROWSER_POLICY` on the
listener processes and `REMUDA_BROWSER_CLIENT` on the Browser and publisher,
pointing to their respective JSON files. Use separate 32-byte X25519 publisher
and Browser key pairs. Credential files carry the private key and must have
restricted permissions. Keep them on their respective clients.

A listener policy contains `publisher` and `browser` public keys in Base64
and an exact canonical `document` (such as `remuda:///project/plan.md`), an
explicit `directory` grant (such as `remuda:///project`), or both. The
directory grant includes its descendants. Each client file contains
`endpoint` (listener address and port), `server` (listener's Base64 public
key), and `private` (that client's Base64 private key). SSH authentication
and Browser Drive authentication are configured independently.

For a file served directly from the listener machine, set a `source_file`
grant, for example
`"source_file": {"uri":"remuda:///source/plan.md","path":"/absolute/plan.md"}`.
Give viewers the URI using `remuda browser link`. The authenticated Browser
reads this exact file through the Drive chunk protocol without making a
Drive copy. The alias is used for direct opens and does not appear in Drive
listings. The service opens a regular file when it loads its policy, reads
in-place changes, and accepts files up to 1 MiB. Reload the listener policy
after replacing the file or to revoke its alias. Use an absolute path in a
directory controlled by the listener operator.

An explicit terminal OSC 8 `file://` link can open in the document reader
from an Open Remuda session. For a peer session, the source listener must
grant that exact file with `"allow_cluster_read": true` inside its
`source_file` policy entry. This shares that one file with admitted cluster
nodes. The viewer pins the session's source node and reads through its listener.
The local file on the viewer remains separate from the source node's file.
Plain terminal paths have no link metadata. In the cluster TUI, click an
underlined remote file link for a text preview, then press Escape to return.
Use the GUI to read supported images. In a native Open Browser workspace,
the SSH host's cluster identity must match the pinned Browser listener, and
that listener must grant the exact file to the Browser credential. The legacy
SSH terminal path does not resolve source-node file links.

Use one policy without relay fields when the publisher and Browser connect
to one listener. For cross-node delivery, both listeners must be admitted to
the same cluster and carry the matching document or directory grant:

- On publisher-side node A, add `route_to` with B's full fingerprint and
  give the publisher A's address and pinned public key.
- On Browser-side node B, add `relay_publisher` with A's Base64 node
  public key and give the Browser B's address and pinned public key.

With a live Browser, the Butler coordinator asks the selected session to
write its document into the granted Drive location. After publication succeeds
and the session reports the canonical URI, the coordinator runs
`remuda browser open-document REQUEST_ID VFS_URI` using its publisher
credential. The command returns structured JSON. Report `displayed` when it
arrives. For any other status, including `no_active_browser`, `read_failed`,
`denied`, `busy`, `conflicting_request`, or `unknown`, report the actual result and return the URI so the owner can open it manually.
Keep only one designated Browser active for a given route. Reuse the request ID
when checking the outcome of the same request.

For example, a session asked to write and open a design document can run:

```sh
remuda vfs put ./design.md 'remuda:///project/design.md'
```

After the upload succeeds, report `remuda:///project/design.md` to the Butler
coordinator. Choose a path inside the Browser route's approved Drive grant.
If the deployment requires a specific replication count, follow that
configuration and wait for the requested copies before reporting readiness.

The Butler coordinator keeps the request ID with the task and invokes:

```sh
request_id=$(uuidgen)
remuda browser open-document "$request_id" 'remuda:///project/design.md'
```

Use a distinct ID for each new open and reuse the same ID when checking
one request again. The coordinator runs with its existing publisher-side
`REMUDA_BROWSER_CLIENT` configuration. The writing session needs VFS access
and reports the URI through its existing Butler handoff.

## Menu bar and system tray

Run `remuda tray` on macOS or Windows to start the default daemon if needed
and show the Remuda icon. **Open Remuda** opens the node GUI for the same daemon
used by the CLI. **Open Browser…** asks for an SSH host or alias and opens the
remote client. **Quit Tray** removes the icon. Open windows, the daemon, and its
sessions keep running. The desktop nightly includes the tray in `remuda-gui`.

On macOS, closing the Remuda window leaves the GUI available in the Dock.
Click the Dock icon, choose **Open Remuda** in the tray, or run `remuda gui`
to reopen or raise that window. Remuda and Browser remember their window
positions and sizes separately. **Cmd+Q** quits the foreground GUI.
**Quit Tray** removes the menu bar icon. The Remuda daemon and its sessions
continue running in either case.

The internal `remuda-gui --internal-build-id` probe prints the build identifier
embedded by `remuda` and exits before opening a window or reading state.
It identifies a build but does not authenticate the executable. Older GUI
versions do not support this probe and may open a window for an unknown option;
callers must establish compatibility and apply a timeout before invoking it.
To test the build-ID contract against real CLI and host binaries, build them
with the same `REMUDA_VERSION` and `REMUDA_BUILD` used for the GUI, then run:

```sh
REMUDA_GUI_BUILD_CLI=/absolute/path/to/remuda REMUDA_GUI_BUILD_HOST=/absolute/path/to/remuda-session-host cargo test --locked --manifest-path gui/Cargo.toml --test build_id gui_cli_and_host_identify_the_same_build -- --ignored --exact
```

Pass those same version/build variables to this test's Cargo invocation too.

On macOS, `remuda gui` launches `remuda-gui` from the same directory as the
resolved `remuda` executable. To build and install the GUI manually, run
`cargo build --release --locked --manifest-path gui/Cargo.toml`,
then place `gui/target/release/remuda-gui` beside the installed `remuda`.
The built-in GUI does not support named servers (`remuda -s NAME gui`) yet.
An installed mod declaring the `gui` command keeps precedence; in that case,
run the sibling `remuda-gui` executable directly to open this GUI.

The launcher can also use a managed GUI at
`<install-dir>/.remuda-gui/builds/build-<build>/remuda-gui`, where `<build>` is
the complete build string printed after `remuda ` by `remuda --version`. A
manual `remuda-gui` sibling takes precedence. Managed build entries must never
be modified or removed while a window may be running; the launcher starts the
build-specific path so that window's helper processes keep the same executable.
The nightly installer creates these entries. A window opened earlier
from a mutable sibling is not retroactively pinned by this launcher.
Selection checks the existing path components, but does not protect against
another process replacing them concurrently; future installation must keep
managed entries stable, including while a GUI is starting or running.

To run the macOS launcher rollback test, build `remuda` twice from the same
checkout with distinct `REMUDA_BUILD` values, save both binaries, and run:

```sh
REMUDA_GUI_CLI_A=/absolute/path/to/first/remuda REMUDA_GUI_CLI_B=/absolute/path/to/second/remuda cargo test --locked -p remuda --test gui_launcher macos::actual_distinct_builds_preserve_running_gui_and_rollback -- --ignored --exact
```

The test starts executable probes at both managed paths and swaps only files
inside its disposable directory; it does not test an installer or GPUI window.

# Peer-list acceptance

Run `sh gui/tests/peer_list_acceptance.sh` from the repository. It builds the
GUI unless `REMUDA_GUI_ACCEPTANCE_BIN` names an executable already built from
this checkout. `REMUDA_GUI_ACCEPTANCE_TARGET` changes the GUI build directory.
The ignored integration test starts isolated local daemons and uses loopback;
it checks the authenticated peer worker, session instance, invalid target and
offline peer. It does not exercise a real GPUI window or a physical network.

# Local view acceptance

On macOS, to run the explicitly ignored real-daemon GPUI acceptance test, build
from the same checkout (adjust paths for `CARGO_TARGET_DIR`):

```sh
cargo build -p remuda --bin remuda
cargo build --manifest-path gui/Cargo.toml --bin remuda-gui
cargo build --manifest-path gui/Cargo.toml --example real_local_view
REMUDA_GUI_ACCEPTANCE_REMUDA="$PWD/target/debug/remuda" REMUDA_GUI_ACCEPTANCE_WORKER="$PWD/gui/target/debug/remuda-gui" "$PWD/gui/target/debug/examples/real_local_view"
```

The supervisor uses temporary runtime, config, data and state directories, starts
an in-process-backend local daemon, and stops it on exit. It verifies an actual
session reaches the GPUI model and its row is laid out; TestWindow does not
assert physical window pixels, fonts or OS input. The normal GUI test suite
includes cancellation and failure-path checks. Commands run in separate
sessions and cleanup signals only their owned process groups; a descendant that
creates a new session is outside that scope.

# Worker compatibility

Read-only GUI workers accept legacy requests as well as ABI-tagged requests.
New GUI windows require a matching response envelope and show a restart notice
on an incompatible response. The input bridge requires its ready greeting
before sending bytes from an attached GUI session. These markers
identify a protocol revision, not an exact executable build. Changes to either
protocol must update the marker and exercise both directions of compatibility.
An already-running pre-fence GUI cannot be retroactively protected; do not use
this mechanism as evidence that replacing its executable preserves its window.

To check actual pre-fence and current node-worker formats, build the GUI from
commit `76cd7fa`, then run from this checkout:

```sh
REMUDA_GUI_OLD_BINARY=/absolute/path/to/old/remuda-gui cargo test --locked --manifest-path gui/Cargo.toml --test worker_abi_transition -- --ignored
REMUDA_GUI_OLD_BINARY=/absolute/path/to/old/remuda-gui cargo test --locked --manifest-path gui/Cargo.toml --bin remuda-gui terminal::input_worker::tests::actual_legacy_input_worker_receives_no_payload -- --ignored --exact
```

These exercise real subprocesses against isolated empty cluster state and a
private fake daemon socket; they do not test an upgrade installer or input
delivery to a live session.
For the real-daemon local view supervisor above, setting
`REMUDA_GUI_EXPECT_STALE=1` and pointing `REMUDA_GUI_ACCEPTANCE_WORKER` to the
pre-fence binary checks that a new TestWindow rejects its legacy list response
and lays out the restart notice. Run the supervisor from the old checkout with
the new worker to check the opposite direction. Neither test replaces a running
executable or exercises a physical window.
