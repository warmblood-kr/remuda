use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::Result;

#[derive(Deserialize)]
pub(crate) struct Package {
    pub name: String,
    pub manifest_path: PathBuf,
    pub dependencies: Vec<Dependency>,
    pub targets: Vec<Target>,
}

#[derive(Deserialize)]
pub(crate) struct Dependency {
    pub name: String,
    pub rename: Option<String>,
    pub path: Option<PathBuf>,
    pub kind: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Target {
    pub name: String,
    pub src_path: PathBuf,
    pub kind: Vec<String>,
}

impl Target {
    pub fn kind(&self) -> &str {
        &self.kind[0]
    }

    pub fn is_library(&self) -> bool {
        matches!(self.kind(), "lib" | "rlib" | "dylib" | "proc-macro")
    }
}

pub(crate) struct Source {
    pub package: usize,
    pub syntax: syn::File,
}

pub(crate) struct Repository {
    pub packages: Vec<Package>,
    pub sources: BTreeMap<String, Source>,
    pub revision: String,
}

fn command(program: &str, args: &[&str], cwd: &Path) -> Result<Vec<u8>> {
    let output = Command::new(program).args(args).current_dir(cwd).output()?;
    if !output.status.success() {
        return Err(format!(
            "{program} {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(output.stdout)
}

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
}

fn metadata(root: &Path, manifest: &str) -> Result<Metadata> {
    let args = [
        "metadata",
        "--no-deps",
        "--locked",
        "--format-version",
        "1",
        "--manifest-path",
        manifest,
    ];
    Ok(serde_json::from_slice(&command("cargo", &args, root)?)?)
}

impl Repository {
    pub fn load() -> Result<Self> {
        let cwd = std::env::current_dir()?;
        let root = command("git", &["rev-parse", "--show-toplevel"], &cwd)?;
        let root = Path::new(std::str::from_utf8(&root)?.trim_end()).canonicalize()?;
        let revision = command("git", &["rev-parse", "HEAD"], &root)?;
        let revision = std::str::from_utf8(&revision)?.trim_end().to_owned();
        let mut packages = Vec::new();
        for manifest in [
            "Cargo.toml",
            "remuda-browser/gui/Cargo.toml",
            "remuda-browser/gui/android/Cargo.toml",
            "remuda-browser/tui/Cargo.toml",
        ] {
            packages.extend(metadata(&root, manifest)?.packages);
        }
        packages.sort_by(|a, b| a.manifest_path.cmp(&b.manifest_path));
        packages.dedup_by(|a, b| a.manifest_path == b.manifest_path);

        for package in &mut packages {
            package.targets.sort_by(|a, b| {
                (&a.src_path, &a.kind, &a.name).cmp(&(&b.src_path, &b.kind, &b.name))
            });
            for target in &mut package.targets {
                target.src_path = target.src_path.strip_prefix(&root)?.to_owned();
            }
        }

        let inventory = command(
            "git",
            &[
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ],
            &root,
        )?;
        let mut sources = BTreeMap::new();
        for file in std::str::from_utf8(&inventory)?.split_terminator('\0') {
            if !file.ends_with(".rs") {
                continue;
            }
            let absolute = root.join(file);
            let package = packages
                .iter()
                .enumerate()
                .filter_map(|(index, package)| {
                    let directory = package.manifest_path.parent()?;
                    absolute
                        .starts_with(directory)
                        .then(|| (directory.components().count(), index))
                })
                .max()
                .map(|(_, index)| index);
            let Some(package) = package else { continue };
            if !absolute.is_file() {
                continue;
            }
            let text = std::fs::read_to_string(&absolute)?;
            let syntax = syn::parse_file(&text).map_err(|err| {
                format!(
                    "{file}:{}: cannot parse Rust source: {err}",
                    err.span().start().line
                )
            })?;
            sources.insert(file.to_owned(), Source { package, syntax });
        }
        Ok(Self {
            packages,
            sources,
            revision,
        })
    }
}

/// Normalize module paths without consulting files outside the source inventory.
pub(crate) fn source_path(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            _ => return None,
        }
    }
    Some(parts.join("/"))
}
