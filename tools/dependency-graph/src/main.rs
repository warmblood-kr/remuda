mod combined;
mod modules;
mod references;
mod render;
mod repository;

use std::path::PathBuf;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const USAGE: &str =
    "Usage: remuda-dependency-graph OUTPUT_DIR [--focus REPO_FILE | --combined] [--data-only]";

fn main() {
    if let Err(error) = run() {
        eprintln!("dependency graph: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let out = args.next().ok_or(USAGE)?;
    if out == "--help" || out == "-h" {
        println!("{USAGE}");
        return Ok(());
    }
    let mut focus = None;
    let mut images = true;
    let mut combined = false;
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--focus") if focus.is_none() => {
                focus = Some(
                    args.next()
                        .and_then(|file| file.into_string().ok())
                        .ok_or(USAGE)?,
                );
            }
            Some("--combined") => combined = true,
            Some("--data-only") => images = false,
            _ => return Err(USAGE.into()),
        }
    }
    if combined && focus.is_some() {
        return Err(USAGE.into());
    }
    let out = PathBuf::from(out);
    let repo = repository::Repository::load()?;
    let graph = references::Graph::scan(&repo);
    if combined {
        return combined::write(&graph, &out, images);
    }
    render::write(&graph, &out, focus.as_deref(), images)?;
    println!(
        "Wrote {} files, {} dependency edges, and {} unresolved imports to {}",
        graph.files.len(),
        graph.edges.len(),
        graph.unresolved.len(),
        out.display()
    );
    Ok(())
}
