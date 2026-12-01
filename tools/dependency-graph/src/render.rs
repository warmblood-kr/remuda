use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{BufWriter, Write as _};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::references::{Graph, Kind};
use crate::Result;

pub(crate) fn write(graph: &Graph, out: &Path, focus: Option<&str>, images: bool) -> Result<()> {
    if let Some(file) = focus {
        if !graph.files.iter().any(|source| source.file == file) {
            return Err(format!("focus file is outside the Rust source inventory: {file}").into());
        }
    }
    fs::create_dir_all(out)?;
    let mut json = BufWriter::new(File::create(out.join("dependencies.json"))?);
    serde_json::to_writer_pretty(&mut json, graph)?;
    writeln!(json)?;
    json.flush()?;
    write_references(graph, out)?;
    write_modules(graph, out)?;
    let engine = if images && focus.is_none() && supports_engine("sfdp") {
        "sfdp"
    } else {
        "dot"
    };
    for (name, kind) in [("internal", Kind::Internal), ("external", Kind::ThirdParty)] {
        let graph_file = if focus.is_some() {
            format!("{name}-focus")
        } else {
            name.into()
        };
        let dot_file = out.join(format!("{graph_file}.dot"));
        fs::write(&dot_file, dot(graph, &kind, focus))?;
        if images {
            render_images(out, &graph_file, engine, focus.is_none())?;
        }
    }
    Ok(())
}

pub(crate) fn render_images(out: &Path, name: &str, engine: &str, overview: bool) -> Result<()> {
    match render_with_engine(out, name, engine, overview) {
        Ok(()) => Ok(()),
        Err(error) if engine != "dot" => {
            eprintln!("dependency graph: {error}; retrying {name} with dot");
            render_with_engine(out, name, "dot", overview)
        }
        Err(error) => Err(error),
    }
}

fn render_with_engine(out: &Path, name: &str, engine: &str, overview: bool) -> Result<()> {
    let dot_file = out.join(format!("{name}.dot"));
    for format in ["svg", "png"] {
        let mut dot = Command::new("dot");
        dot.arg(format!("-K{engine}")).arg(format!("-T{format}"));
        if engine == "dot" && overview {
            dot.args(["-Gnslimit=2", "-Gnslimit1=2", "-Gmclimit=0.1"]);
        }
        if format == "png" {
            dot.args(["-Gsize=28,28", "-Gdpi=120"]);
        }
        let output = dot
            .arg(&dot_file)
            .arg("-o")
            .arg(out.join(format!("{name}.{format}")))
            .output()
            .map_err(|err| {
                format!("run Graphviz dot: {err} (install Graphviz or pass --data-only)")
            })?;
        if !output.status.success() {
            return Err(format!(
                "render {name}.{format} with {engine} ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )
            .into());
        }
    }
    Ok(())
}

pub(crate) fn supports_engine(engine: &str) -> bool {
    Command::new("dot")
        .arg(format!("-K{engine}"))
        .arg("-Tsvg")
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|result| result.status.success())
}

fn write_references(graph: &Graph, out: &Path) -> Result<()> {
    let mut table = BufWriter::new(File::create(out.join("dependencies.tsv"))?);
    writeln!(table, "from\tkind\tto\tsites\tfirst_line\tfirst_path")?;
    for edge in &graph.edges {
        let first = edge
            .references
            .first()
            .expect("edges are created with a reference");
        writeln!(
            table,
            "{}\t{}\t{}\t{}\t{}\t{}",
            edge.from,
            edge.destination.kind.name(),
            edge.destination.to,
            edge.references.len(),
            first.line,
            first.path
        )?;
    }
    table.flush()?;
    Ok(())
}

fn write_modules(graph: &Graph, out: &Path) -> Result<()> {
    let mut table = BufWriter::new(File::create(out.join("modules.tsv"))?);
    writeln!(table, "file\tpackage\ttarget_kind\ttarget\tmodule")?;
    for file in &graph.files {
        for module in &file.modules {
            let scope = &graph.scopes[module.scope];
            writeln!(
                table,
                "{}\t{}\t{}\t{}\t{}",
                file.file, file.package, scope.kind, scope.target, module.path
            )?;
        }
    }
    table.flush()?;
    Ok(())
}

fn dot(graph: &Graph, kind: &Kind, focus: Option<&str>) -> String {
    let title = match kind {
        Kind::Internal => "Internal file references",
        _ => "Direct external crate references",
    };
    let title = focus.map_or_else(|| title.into(), |file| format!("{title} — {file}"));
    let splines = if focus.is_some() { "true" } else { "line" };
    let mut output = format!(
        "digraph dependencies {{\n  graph [label={}, labelloc=t, overlap=prism, splines={splines}];\n  node [shape=box, style=\"rounded,filled\", fontname=\"sans-serif\", fontsize=10];\n  edge [color=\"#63758c88\", arrowsize=0.55];\n",
        quote(&title)
    );
    let known_files: BTreeMap<_, _> = graph
        .files
        .iter()
        .map(|file| (file.file.as_str(), file))
        .collect();
    let mut files = BTreeSet::new();
    let mut externals = BTreeSet::new();
    for edge in &graph.edges {
        if &edge.destination.kind != kind {
            continue;
        }
        let from = edge.from.as_str();
        let to = edge.destination.to.as_str();
        if focus.is_some_and(|focus| focus != from && (kind != &Kind::Internal || focus != to)) {
            continue;
        }
        files.insert(from);
        let target = if kind == &Kind::Internal {
            files.insert(to);
            to.to_owned()
        } else {
            externals.insert(to);
            format!("crate:{to}")
        };
        let _ = writeln!(
            output,
            "  {} -> {} [tooltip={}];",
            quote(from),
            quote(&target),
            quote(&format!("{} reference sites", edge.references.len()))
        );
    }
    if let Some(focus) = focus {
        files.insert(focus);
    } else if kind == &Kind::Internal {
        files.extend(known_files.keys().copied());
    }
    for name in files {
        let file = known_files[name];
        let color = match file.package.as_str() {
            "remuda-core" => "#ddedfd",
            "remuda-native" => "#e4f2e8",
            "remuda-gui" => "#f1e6fa",
            _ => "#e9edf2",
        };
        let scopes: BTreeSet<_> = file
            .modules
            .iter()
            .map(|membership| {
                format!(
                    "{}: {}",
                    graph.scopes[membership.scope].target, membership.path
                )
            })
            .collect();
        let tooltip = format!(
            "{name}\n{}",
            scopes.into_iter().collect::<Vec<_>>().join("\n")
        );
        let _ = writeln!(
            output,
            "  {} [fillcolor=\"{color}\", tooltip={}];",
            quote(name),
            quote(&tooltip)
        );
    }
    for package in externals {
        let _ = writeln!(
            output,
            "  {} [label={}, fillcolor=\"#ffedcf\", shape=ellipse];",
            quote(&format!("crate:{package}")),
            quote(package)
        );
    }
    output.push_str("}\n");
    output
}

pub(crate) fn quote(value: &str) -> String {
    format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
    )
}
