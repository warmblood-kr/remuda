# Build components against contracts, integrate binaries after build

## Outcome

A change inside the daemon is reviewable without recompiling Browser and CLI implementations that did not change. Browser, CLI, daemon and session host can build independently after consuming shared contracts. Same-revision native artifacts meet only in integration and packaging. Keep the repository together; separate crates by authority and build graph, not by naming.

### Starting state and destination

| Pair | As-is | Boundary and preserved behavior |
| --- | --- | --- |
| Browser/TUI ↔ Node | Browser directly depends on `remuda-node`; identity and parts of the wire contract already live in core/client-core. UI polling, presentation controllers, desktop lifecycle and other code are compiled with Node. | Presentation and contracts are client-owned; actual processes, local permission checks and storage remain Node-owned. Keep desktop and nodeless/paired navigation, notifications and refresh using the same real session identity. |
| CLI ↔ daemon | Shared Request/Response over local IPC already exists. Dedicated `remuda-daemon` exists, but CLI can still serve the daemon and shares implementation and launcher facilities. | CLI reads/writes through the existing shared protocol. Spawn/stop/readiness are an OS adapter. Keep one coherent CLI command surface, exit codes and no unexpected daemon startup for read-only commands. |
| Daemon ↔ session host | Separate executable and local wire exist; host/server, supervisor and client live in one Node library. Session host owns PTY and an attempt ledger with exact-instance validation. | A shared host wire carries whole operations and typed outcomes; host owns PTY and durable outcomes, daemon owns lifecycle/recovery. Preserve reload and ambiguous-input handling without merging the implementations back together. |
| Private boundaries | Node decides cluster membership, permissions, process ownership and storage. | No new public endpoint, authorization grant, client-side authority, or deployment change. |

## Unfolding sequence

1. **Make the old seam visible.** Pin a baseline revision and record the existing package graph with `cargo tree`. Separate build-only, runtime smoke and PR-green wall time. Establish negative graph probes and native positive integration probes; in early slices graph probes report remaining edges rather than pretending they are gone.
2. **Client responsibilities first.** Import existing session/SSH/preview/link contracts directly. Move mouse translation and status polling (injected fetch) out of Node, keeping Node re-exports and adapters. Follow with presentation-controller readiness, desktop lifecycle adapter and client-only reads. Keep browser capabilities working against real local and paired endpoints. A build-only Browser job must eventually have no Node dependency for each supported target.
3. **CLI speaks protocol, companion owns serving.** Start with a testable client/request and launcher seam. Then move foreground server entry and the CLI's remaining local operations behind narrow adapters; preserve package entrypoints. The independent CLI build must not contain the daemon implementation. Run list/start/stop/help and deliberate failure checks on the packaged pair.
4. **Host protocol before moving runtime.** Isolate DNS-independent local framing, caps, exact instance, request/outcome identity and input-delivery contracts from host internals. Then split the executable owner from the supervisor adapter. Prove IPC in both live directions needed for the current artifact, reload a live sentinel session and recover the original result after a lost reply without duplicate input. Same-build is supported before stable release; historical permutations and downgrade are not required. Keep genuine data migration and live session continuity separate.
5. **Build once per platform and join for integration.** Publish internal artifacts keyed by revision, OS, arch, profile and lockfile. Independent build jobs should not wait for an unrelated runnable; use platform-native tests only where they add distinct signals. Retain complete existing coverage while measuring candidate against control, then remove proven duplicates. Track PR-to-green time and runner-minutes separately.

## Driver Relay

Each slice records the starting SHA, owned boundary, preserved observable behavior, output/patch and exact test evidence. Independent discoveries are parallel; implementation is merged in dependency order, with one owner per file set. No runtime deployment is part of a devel merge. Each PR must describe any dependency that remains and distinguish tests run from tests still required. A failed gate blocks that PR; do not waive checks or leave a half-moved edge marked complete. Update this plan after each verified merge with the next cross-boundary block and its acceptance case.

