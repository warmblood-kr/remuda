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

Use `rg '^native/src/ssh_workspace\.rs\t' /tmp/remuda-dependencies/dependencies.tsv` to read a file's outgoing references. The rows also support reverse lookups by filtering the destination column. Use `--focus native/src/ssh_workspace.rs` to produce smaller pictures for a file's incoming and outgoing edges. The JSON and TSV remain complete. Use `--data-only` on a machine without Graphviz to get JSON, TSV, and DOT.

The **Rust dependency graph** workflow publishes the report as the `rust-dependency-graph` artifact on pull requests, merge queues, and pushes to `devel` or `main`. It builds the analysis utility independently of the product. Edges describe references and carry no architecture threshold.

## How to read the graph

- An arrow points from the referring Rust file to the directly named internal file or external Cargo package. Cargo aliases such as `gpui` resolve to the declared package name, such as `gpui-pre`. The external graphs stop at those direct packages.
- An inline module shares its containing file. An out-of-line `mod` declaration supplies module membership, including literal `#[path]` variants. The `scopes` array identifies the Cargo target for each indexed module. Files with no indexed declaration still appear in the inventory. Membership is distinct from a reference edge.
- The scanner parses `use`, re-exports, `extern crate`, and qualified paths, including imports inside functions. Edges follow the named module to its source file. A facade's re-export remains a reference to that facade. Its own outgoing edge captures the next step.
- The graph combines source across platform and feature branches. It is a syntax-based architecture inventory. Rust name resolution through inferred types, glob-expanded names, macro-generated code, and `include!` is outside the scan. Explicit imports whose root or module cannot be associated with a file or package are available under `unresolved`. Vendor sources are outside Remuda's package inventory.
