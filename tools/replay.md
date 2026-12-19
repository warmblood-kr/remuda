# Replay workspace decisions

From the repository root with Bash, jq, Git and the project Rust toolchain:

```sh
tools/replay prepare
tools/replay run notification-back
```

Edit the controllers under `remuda-node/src/workspace/controllers` or the JSON in
its `scenarios` directory and repeat only the second command. You can supply a
JSON path instead of a name, or pass `--source path/to/controller-copy` with all
seven Lua files. Paths are relative to the repository root. On Windows use
`bash tools/replay` with the same arguments.

The development command calls the prepared Rust test executable directly.
It checks its hash and Rust source/manifests before running. Prepare again after
changing Rust, dependencies, toolchains or build configuration. A fresh build
checks the disk recipe against the embedded workspace in the normal unit suite.
Editing Lua here does not update installed apps.

Use version 1, a nonempty id and ordered steps as in notification-back.json.
The notification route receives actual event facts and owns the allowed commands.
The test records accepted decisions and resulting states. An unexpected fallback
to a different source fails even if it returns the expected command. A malformed
case, missing source, zero matches or an unexpected decision exits nonzero.
Replay does not start a daemon or render a window.

## Document review

Run `tools/replay run review-return` for a successful document read or
`tools/replay run review-cancel` to deliver a completion after cancellation.
These are v1 scenarios. Each exit checks both the child decision and the
parent's response to `review.returned`. The separate `focus_draft` field checks
the Rust route's result. A late completion must produce no accepted command.
Use `review.failed` in place of `review.cancelled` to inject a read failure.

The native adapter tests use the same two files for expected read counts,
cancellation and document focus. They exercise real focus changes in GPUI's
test window and Escape in the TUI with fixture data. These tests require a
normal Rust test build. The external command only checks the policy route.
