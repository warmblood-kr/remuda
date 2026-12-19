# What `remuda reload` keeps (#713)

To reload your live daemon, follow [reload-checklist.md](reload-checklist.md).

`remuda reload` (Unix) moves a running daemon onto another build. The old
daemon hands its socket and its host-backed sessions to the new one, then
exits. This page says what crosses over and what starts fresh. If anything
goes wrong before the new daemon serves, the old daemon takes everything
back and nothing below applies.

## Kept

- **Host-backed sessions.** Their processes, screens and scrollback keep
  running in their session hosts. The new daemon claims the hosts. An act
  already running (input, resize, close) finishes and is answered. New
  host-backed acts are refused while the old daemon drains, which usually
  takes well under a second; send them again.
- **The socket and the clients waiting on it.** The listening socket passes
  to the new daemon with its backlog, so a client that connects mid-reload
  is answered by whichever daemon accepts it. The socket lock passes too,
  and names the new pid.
- **Requests the old daemon already accepted.** They are answered if they
  finish within 10 s of the handover.

## Not kept: the Lua image starts fresh

The new daemon has its own Lua interpreter and runs `init.lua` again, as
any daemon does at start. Gone with the old interpreter:

- globals and module state;
- timers and schedules (`remuda.after`, `remuda.schedule`);
- tools and words registered at runtime, unless `init.lua` or a mod
  registers them again;
- **pending replies** (`remuda.pending`) still waiting 10 s after the
  handover. Their callers get "daemon reloaded into a new build; this reply
  was lost, run the command again". Asking again reaches the new daemon.

The old daemon then ends what a clean `remuda stop` ends, except the
sessions and the socket:

- processes its Lua started (`remuda.process`) are killed, so they do not
  keep running beside the new daemon's own;
- modules are stopped, and their stop hooks run.

Code that must survive a reload keeps its state outside the image: in the
file store (`remuda drive`), in a file, or in a session.

## Refused, nothing changes

A reload refuses, and leaves the old daemon as it was, when:

- a session is in-process, not host-backed (it would end);
- the new build cannot drive a host;
- either side is older than `remuda reload`, or they speak different
  handoff versions.

`remuda reload --check` reports these without changing anything.
`remuda upgrade` runs a reload after installing; a refusal there leaves the
old daemon serving and says why.

After a reload, `remuda reload` and `remuda upgrade` both check the new
daemon: it answers as the new build, lists every session it took over, and
loaded `init.lua`. A failed check exits 1 and names what failed. The new
daemon still serves, since the old one is gone.
A session whose host had already died before the reload is named, not
counted as moved, and does not fail the check.

## Prepare an exact update for a reload check

`remuda daemon prepare [VERSION] [--butler VERSION]` downloads on the
installation's existing channels and records the exact release and archive
checksum under Remuda's data directory, in `update-candidates`. Omitting a
version selects the channel's published release once. An unpinned official
Butler installation is eligible for preparation alongside the daemon.

On Unix, pass the returned `daemon` path to
`remuda reload --check --binary PATH` to inspect the candidate against the
running daemon. Preparation is also available on Windows. It leaves the
installed executables and mod files in place and never requests a reload.
The candidate is owned by the operator and can be removed after inspection.

On Unix, `remuda daemon apply CANDIDATE_ID` explicitly installs and activates
the prepared Node from the verified local archive, then applies the prepared
Butler when present. The CLI keeps its independent version. Use
`remuda daemon apply-node CANDIDATE_ID` to apply only the daemon and host.
If the Node activates but Butler is busy, the command reports the Node result
and leaves Butler pending. Use `apply` again once Butler is idle. The activation
record can reconcile a lost reply when the expected installed and running
builds, prior session identities, startup configuration, and active Butler
release are all independently observable. Otherwise it reports an unresolved
activation requiring inspection. Windows candidates remain staged.

Append `--when-idle` to `apply` or `apply-node` to require a guarded
handover. The running daemon must support it, and loaded mods must report
readiness. If the initial check finds in-flight work or a daemon that lacks
guarded handover support, the candidate remains staged. When work arrives
after the initial check, the transition can still defer before ownership moves.
Check the reported running version and retry once the work settles.

On macOS and Linux, `remuda daemon apply-butler CANDIDATE_ID` applies the
prepared Butler to a daemon already running the exact Node build in the
candidate. The ID is the final directory component printed by `prepare`
(for example `node-fb4C13`). Application waits for a separate explicit
invocation when Butler is busy or when the candidate changes database
migrations. If the new activation fails, Remuda restores the previous
package directory and reports the failure.

### Scheduled preparation

`remuda daemon auto-prepare on` enables headless preparation for this
installation. The daemon checks on its next background tick and then every
six hours. `remuda daemon auto-prepare status` shows the last check and
prepared candidate. `remuda daemon auto-prepare off` pauses future checks.
Updates exposes the same controls and shows the exact prepared versions. On
Unix, the operator can apply the selected candidate from Updates or the CLI.
An interrupted activation stays visible while its prior sessions and running
components are being verified.

### One target through a cluster coordinator

On Unix, set `remuda daemon rollout allow COORDINATOR` locally on a target
before that authenticated node can act as its update coordinator. This grant
applies to prepared updates. It accepts a peer alias or fingerprint and
stores the resolved identity. `remuda daemon rollout off` removes the grant
for subsequent requests and for jobs that have yet to begin.

From the coordinator, `remuda daemon rollout prepared TARGET` shows the
target's scheduled selection. Submit that exact selection with
`remuda daemon rollout start TARGET JOB_ID CANDIDATE_ID NODE_BUILD [BUTLER_RELEASE]`.
Use a unique job ID with 32 lowercase hexadecimal characters. A successful
submission records acceptance. Check the result with
`remuda daemon rollout status TARGET JOB_ID`. A busy target leaves the job
accepted with its reason. Repeat the same start request to advance or recover
the job. An applying or unverified job's recovery checks live state without
running the update again. A second job with different parameters cannot use
the same ID.

A target reports `Applied` after observing the expected running build, the
installed Node components, the prior session identities, and the active
Butler release. This target command does not select the next cluster node.

### Apply to a cluster in order

On the coordinator, run `remuda daemon rollout plan CANARY TARGET ...`.
Each Unix target must have granted the coordinator and staged the same exact
Node and Butler releases. The coordinator itself stays outside the rollout.
Planning records each target's candidate and a durable job ID without applying
anything. Run `remuda daemon rollout resume` to enable the plan and inspect it
with `remuda daemon rollout progress`.

The running coordinator daemon works through targets in the given order.
It queries the target's live builds and compares the original session
identities through the authenticated cluster connection before advancing.
A refused or unreachable target holds its position. Restarting the coordinator
continues from the saved position and uses the same job ID.

`remuda daemon rollout pause` holds further submissions. An activation already
accepted on a target may finish. The controller can record its verified result
while paused, then resumes from the next unverified target.

Use `remuda daemon rollout watch CANARY TARGET ...` when the group should
continue with future releases. Leave automatic preparation enabled on the
targets. After a cycle verifies, the coordinator waits for the next matching
newer pair to be staged on every target. It keeps the same order and never
starts a second cycle for the same builds or for a downgrade. Pause persists
across cycles and coordinator restarts. The Tray Updates window reads the same
plan and provides pause and resume.
