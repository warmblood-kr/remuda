# Rust dependency graph

Run from a checkout with Git, Cargo, and Graphviz (`dot`) on PATH.

```sh
cargo run --locked --manifest-path tools/dependency-graph/Cargo.toml -- /tmp/remuda-dependencies
```

| File | Contents |
| --- | --- |
| `dependencies.json` | File and module membership per Cargo target, direct edges with line and column evidence, and unresolved explicit imports. |
| `dependencies.tsv` | One line per edge with its kind, source, destination, number of sites, and first source line. |
| `modules.tsv` | File-to-module membership with its Cargo package and target. |
| `internal.dot`, `.svg`, `.png` | File-to-file references across Remuda packages. |
| `external.dot`, `.svg`, `.png` | File-to-crate references to direct third-party Cargo dependencies. Standard-library edges are available in the data. |

Use `rg '^remuda-node/src/connection/ssh/workspace\.rs\t' /tmp/remuda-dependencies/dependencies.tsv` to read a file's outgoing references. The rows also support reverse lookups by filtering the destination column. Use `--focus remuda-node/src/connection/ssh/workspace.rs` to produce smaller pictures for a file's incoming and outgoing edges. The JSON and TSV remain complete. Use `--data-only` on a machine without Graphviz to get JSON, TSV, and DOT.

The **Rust dependency graph** workflow publishes the report as the `rust-dependency-graph` artifact on pull requests, merge queues, and pushes to `devel` or `main`. It builds the analysis utility independently of the product. Edges describe references and carry no architecture threshold.

## Combined file and module graphs

Run `scripts/render-dependencies.sh [OUTPUT_DIR]` from the repository to
generate both views in one command. The default output is
`target/dependency-graph/combined`. Append `--data-only` after the output
directory to produce DOT and TSV without Graphviz.

The scanner is a standalone Cargo package. Its build compiles the scanner
and its parsing and serialization libraries. To reuse a prebuilt executable,
set `REMUDA_DEPENDENCY_GRAPH_BIN` to its absolute path before running the
script:

```sh
cargo build --locked --manifest-path tools/dependency-graph/Cargo.toml
REMUDA_DEPENDENCY_GRAPH_BIN="$PWD/tools/dependency-graph/target/debug/remuda-dependency-graph" \
  scripts/render-dependencies.sh /tmp/remuda-combined-dependencies
```

The scanner runs `cargo metadata --no-deps` to read the Remuda manifests.
Graphviz renders the images. Both operations run without a product build.

- `file-dependencies.{dot,svg,png,tsv}` shows files inside their containing Rust
  modules. Single-file modules appear in their parent cluster.
- `module-dependencies.{dot,svg,png,tsv}` aggregates references between
  top-level Rust module families. Edge weight reflects the number of source
  references. The SVG tooltip gives the within-module count for each family.
- Both views show internal references, direct Cargo crates, and Rust standard
  library references. The DOT, SVG, and PNG hide `std`, `serde`, `serde_json`,
  `base64`, and `libc` to make the architecture easier to read. TSV keeps those edges.
  The combined reports exclude test targets, separate test files including
  `tests.rs`, `*_tests.rs`, and `testing.rs`, and recognized named test module
  references.
  The syntax scan does not evaluate every condition on inline code.

The same script runs in dependency graph CI. The combined files are in the
`combined/` directory of the `rust-dependency-graph` artifact. The SVG
preserves labels at any zoom level. PNG provides a bounded-size overview.

## How to read the graph

- An arrow points from the referring Rust file to the directly named internal file or external Cargo package. Cargo aliases such as `gpui` resolve to the declared package name, such as `gpui-pre`. The external graphs stop at those direct packages.
- An inline module shares its containing file. An out-of-line `mod` declaration supplies module membership, including literal `#[path]` variants. The `scopes` array identifies the Cargo target for each indexed module. Files with no indexed declaration still appear in the inventory. Membership is distinct from a reference edge.
- The scanner parses `use`, re-exports, `extern crate`, and qualified paths, including imports inside functions. Edges follow the named module to its source file. A facade's re-export remains a reference to that facade. Its own outgoing edge captures the next step.
- The graph combines source across platform and feature branches. It is a syntax-based architecture inventory. Rust name resolution through inferred types, glob-expanded names, macro-generated code, and `include!` is outside the scan. Explicit imports whose root or module cannot be associated with a file or package are available under `unresolved`. Vendor sources are outside Remuda's package inventory.
