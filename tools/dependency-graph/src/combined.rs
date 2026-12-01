use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::references::{Graph, Kind, SourceFile};
use crate::render::{quote, render_images, supports_engine};
use crate::Result;

#[derive(Default)]
struct Module<'a> {
    files: Vec<(&'a str, &'a Owner<'a>)>,
    children: BTreeMap<&'a str, Module<'a>>,
}

struct Owner<'a> {
    package: &'a str,
    path: Vec<&'a str>,
    membership: &'a str,
}

impl Owner<'_> {
    fn family(&self) -> String {
        format!(
            "{}::{}",
            self.package,
            self.path.first().unwrap_or(&"crate")
        )
    }
}

type Edges = BTreeMap<(String, Kind, String), usize>;

pub(crate) fn write(graph: &Graph, out: &Path, images: bool) -> Result<()> {
    fs::create_dir_all(out)?;
    let files: BTreeMap<_, _> = graph
        .files
        .iter()
        .filter(|file| !is_test_file(graph, file))
        .map(|file| (file.file.as_str(), owner(graph, file)))
        .collect();
    let mut file_edges = Edges::new();
    let mut module_edges = Edges::new();
    let mut internal_sites = BTreeMap::new();
    for edge in &graph.edges {
        let Some(source) = files.get(edge.from.as_str()) else {
            continue;
        };
        let target = &edge.destination;
        let target_module = if target.kind == Kind::Internal {
            let Some(owner) = files.get(target.to.as_str()) else {
                continue;
            };
            owner.family()
        } else {
            target.to.clone()
        };
        let sites = edge
            .references
            .iter()
            .filter(|site| {
                graph.scopes[site.scope].kind != "test"
                    && !site.module.split("::").skip(1).any(test_component)
            })
            .count();
        if sites == 0 {
            continue;
        }
        file_edges.insert(
            (edge.from.clone(), target.kind.clone(), target.to.clone()),
            sites,
        );
        let source_module = source.family();
        if target.kind == Kind::Internal && source_module == target_module {
            *internal_sites.entry(source_module).or_insert(0) += sites;
        } else {
            *module_edges
                .entry((source_module, target.kind.clone(), target_module))
                .or_insert(0) += sites;
        }
    }

    let file_nodes = file_nodes(&files);
    let module_nodes = module_nodes(&files, &internal_sites);
    for (name, title, detail, nodes, edges, preferred_engine) in [
        (
            "file-dependencies",
            "Remuda · file dependencies",
            "Files grouped by containing Rust module",
            file_nodes,
            file_edges,
            "fdp",
        ),
        (
            "module-dependencies",
            "Remuda · module dependencies",
            "Top-level Rust module families · line weight follows reference sites",
            module_nodes,
            module_edges,
            "sfdp",
        ),
    ] {
        let layout = if images && supports_engine(preferred_engine) {
            preferred_engine
        } else {
            "dot"
        };
        let dot = dot_graph(
            graph,
            title,
            detail,
            &nodes,
            &edges,
            name == "module-dependencies",
        );
        fs::write(out.join(format!("{name}.dot")), dot)?;
        fs::write(out.join(format!("{name}.tsv")), edge_table(&edges))?;
        if images {
            render_images(out, name, layout, true)?;
        }
    }
    println!(
        "Combined graphs include {} Rust files, excluding test files.",
        files.len()
    );
    Ok(())
}

fn test_component(part: &str) -> bool {
    matches!(part, "test" | "tests" | "testing")
        || part.ends_with("_tests")
        || part.starts_with("test_")
}

fn test_path(path: &str) -> bool {
    path.trim_end_matches(".rs").split('/').any(test_component)
}

fn is_test_file(graph: &Graph, file: &SourceFile) -> bool {
    test_path(&file.file)
        || (!file.modules.is_empty()
            && file
                .modules
                .iter()
                .all(|member| graph.scopes[member.scope].kind == "test"))
}

fn owner<'a>(graph: &'a Graph, file: &'a SourceFile) -> Owner<'a> {
    let package = file
        .package
        .strip_prefix("remuda-")
        .unwrap_or(&file.package);
    let member = file.modules.iter().min_by_key(|member| {
        let scope = &graph.scopes[member.scope];
        let priority = match scope.kind.as_str() {
            "lib" => 0,
            "bin" => 1,
            "example" => 2,
            "custom-build" => 3,
            _ => 4,
        };
        (
            priority,
            scope.root.as_deref() != Some(file.file.as_str()),
            member.path.matches("::").count(),
        )
    });
    let Some(member) = member else {
        return Owner {
            package,
            path: vec!["unindexed"],
            membership: "unindexed",
        };
    };
    let scope = &graph.scopes[member.scope];
    let has_library = || {
        graph
            .scopes
            .iter()
            .any(|candidate| candidate.package == scope.package && candidate.kind == "lib")
    };
    let mut path = match scope.kind.as_str() {
        "bin" if scope.target != file.package || has_library() => vec![scope.target.as_str()],
        "example" => vec!["examples", scope.target.as_str()],
        "custom-build" => vec!["build"],
        _ => Vec::new(),
    };
    path.extend(member.path.split("::").skip(1));
    Owner {
        package,
        path,
        membership: &member.path,
    }
}

fn file_nodes(files: &BTreeMap<&str, Owner<'_>>) -> String {
    let mut packages = BTreeMap::<&str, Module<'_>>::new();
    for (&file, owner) in files {
        let has_children = files.values().any(|other| {
            other.package == owner.package
                && other.path.len() > owner.path.len()
                && other.path.starts_with(&owner.path)
        });
        let depth = owner.path.len() - usize::from(!has_children && !owner.path.is_empty());
        let mut module = packages.entry(owner.package).or_default();
        for &name in &owner.path[..depth] {
            module = module.children.entry(name).or_default();
        }
        module.files.push((file, owner));
    }
    let mut output = String::new();
    for (package, module) in packages {
        write_cluster(&mut output, package, package, &module);
    }
    output
}

fn write_cluster(out: &mut String, package: &str, name: &str, module: &Module<'_>) {
    let (fill, border) = palette(package);
    let _ = writeln!(
        out,
        "subgraph {} {{ label={}; style=\"rounded,filled\"; fillcolor=\"{fill}\"; color=\"{border}\"; labeljust=l; labelloc=t; margin=14;",
        quote(&format!("cluster:{name}")),
        quote(name)
    );
    for &(file, owner) in &module.files {
        let basename = file.rsplit('/').next().unwrap_or(file);
        let _ = writeln!(
            out,
            "{} [label={}, tooltip={}];",
            node_id(&Kind::Internal, file),
            quote(basename),
            quote(&format!("{file} · {}", owner.membership))
        );
    }
    for (child, module) in &module.children {
        write_cluster(out, package, &format!("{name}::{child}"), module);
    }
    let _ = writeln!(out, "}}");
}

fn module_nodes(
    files: &BTreeMap<&str, Owner<'_>>,
    internal_sites: &BTreeMap<String, usize>,
) -> String {
    let mut counts = BTreeMap::<_, (&str, usize)>::new();
    for owner in files.values() {
        counts.entry(owner.family()).or_insert((owner.package, 0)).1 += 1;
    }
    let mut out = String::new();
    for (module, (package, count)) in counts {
        let (fill, border) = palette(package);
        let label = if count == 1 {
            module.clone()
        } else {
            format!("{module}\n{count} files")
        };
        let sites = internal_sites.get(&module).copied().unwrap_or_default();
        let _ = writeln!(
            out,
            "{} [label={}, tooltip={}, fillcolor=\"{fill}\", color=\"{border}\"];",
            node_id(&Kind::Internal, &module),
            quote(&label),
            quote(&format!(
                "{module} · {count} source files · {sites} references within the module"
            )),
        );
    }
    out
}

fn palette(package: &str) -> (&'static str, &'static str) {
    match package {
        "core" => ("#eff5fc", "#a5bedc"),
        "gui" => ("#f5effa", "#c5abd6"),
        _ => ("#eff7f3", "#a3c6b6"),
    }
}

fn node_id(kind: &Kind, label: &str) -> String {
    quote(&format!("{}:{label}", kind.name()))
}

fn show_in_diagram(kind: &Kind, target: &str) -> bool {
    !matches!(
        (kind, target),
        (Kind::Standard, "std") | (Kind::ThirdParty, "serde" | "serde_json" | "base64" | "libc")
    )
}

fn dot_graph(
    graph: &Graph,
    title: &str,
    detail: &str,
    nodes: &str,
    edges: &Edges,
    weighted: bool,
) -> String {
    let revision = graph.revision.get(..8).unwrap_or(&graph.revision);
    let mut out = format!(
        "digraph dependencies {{\n\
         graph [bgcolor=\"#fbfcfe\", pad=0.35, overlap=prism, splines=line, \
         fontname=\"Helvetica\", labelloc=t, labeljust=l, outputorder=edgesfirst, start=42, \
         label=<<FONT POINT-SIZE=\"24\"><B>{title}</B></FONT><BR ALIGN=\"LEFT\"/>\
         <FONT POINT-SIZE=\"13\">{detail} · source {revision}</FONT><BR ALIGN=\"LEFT\"/>\
         <FONT POINT-SIZE=\"12\">Referrer → dependency · Blue: internal · Amber: external crate \
         · Gray: Rust standard library · Test files and common libraries hidden</FONT>>];\n\
         node [shape=box, style=\"rounded,filled\", fontname=\"Helvetica\", fontsize=10, \
         margin=\"0.09,0.06\", color=\"#92a2b1\", fillcolor=\"#ffffff\", fontcolor=\"#17293d\"];\n\
         edge [arrowsize=0.45];\n"
    );
    out.push_str(nodes);
    let visible_edges = edges
        .iter()
        .filter(|((_, kind, target), _)| show_in_diagram(kind, target));
    let external: BTreeSet<_> = visible_edges
        .clone()
        .map(|(key, _)| key)
        .filter(|(_, kind, _)| *kind != Kind::Internal)
        .map(|(_, kind, name)| (kind, name))
        .collect();
    for (kind, name) in external {
        let fill = if *kind == Kind::ThirdParty {
            "#fff0cb"
        } else {
            "#edf0f4"
        };
        let _ = writeln!(
            out,
            "{} [label={}, shape=ellipse, fillcolor=\"{fill}\"];",
            node_id(kind, name),
            quote(name)
        );
    }
    for ((source, kind, target), &sites) in visible_edges {
        let color = match kind {
            Kind::Internal => "#4a647b75",
            Kind::ThirdParty => "#97631783",
            Kind::Standard => "#89939e60",
        };
        let width = if weighted {
            (0.65 + 0.48 * f64::from(sites.ilog2())).min(4.0)
        } else {
            0.65
        };
        let _ = writeln!(
            out,
            "{} -> {} [color=\"{color}\", penwidth={width:.2}, tooltip={}];",
            node_id(&Kind::Internal, source),
            node_id(kind, target),
            quote(&format!(
                "{source} → {target} · {sites} direct reference sites"
            ))
        );
    }
    out.push_str("}\n");
    out
}

fn edge_table(edges: &Edges) -> String {
    let mut out = String::from("from\tkind\tto\tsites\n");
    for ((source, kind, target), sites) in edges {
        let _ = writeln!(out, "{source}\t{}\t{target}\t{sites}", kind.name());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::{Package, Repository, Source, Target};

    #[test]
    fn recognizes_in_tree_tests_and_integration_tests() {
        assert!(test_path(
            "remuda/src/session_host/inventory/model_tests.rs"
        ));
        assert!(test_path("remuda/src/tui/tests.rs"));
        assert!(test_path("remuda/src/net/testing.rs"));
        assert!(test_path("gui/tests/nodes_worker.rs"));
        assert!(!test_path("remuda/src/terminal_output.rs"));
    }

    #[test]
    fn same_name_binary_keeps_its_own_module_family() {
        let targets = [("lib", "src/lib.rs"), ("bin", "src/main.rs")];
        let repo = Repository {
            revision: "fixture".into(),
            packages: vec![Package {
                name: "remuda".into(),
                manifest_path: "Cargo.toml".into(),
                dependencies: vec![],
                targets: targets
                    .iter()
                    .map(|(kind, path)| Target {
                        name: "remuda".into(),
                        src_path: (*path).into(),
                        kind: vec![(*kind).into()],
                    })
                    .collect(),
            }],
            sources: targets
                .into_iter()
                .map(|(_, path)| {
                    let source = Source {
                        package: 0,
                        syntax: syn::parse_file("").unwrap(),
                    };
                    (path.into(), source)
                })
                .collect(),
        };
        let graph = Graph::scan(&repo);
        let families: BTreeMap<_, _> = graph
            .files
            .iter()
            .map(|file| (file.file.as_str(), owner(&graph, file).family()))
            .collect();
        assert_eq!(families["src/lib.rs"], "remuda::crate");
        assert_eq!(families["src/main.rs"], "remuda::remuda");
    }
}
