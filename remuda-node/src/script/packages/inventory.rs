//! Read published manifests from the same sources that mod install and update use.

use super::{manifests, mods_dir, parse_manifest, read_source_metadata, MAX_MANIFEST_BYTES};
use crate::distribution::download;
use std::time::{Duration, Instant};
use url::Url;

const CATALOG: &[(&str, &str)] = &[("butler", "warmblood-kr/remuda-butler")];
const LOOKUP_BUDGET: Duration = Duration::from_secs(4);
const LOOKUP_CONCURRENCY: usize = 4;

pub struct Entry {
    pub name: String,
    pub installed: Option<String>,
    pub latest: Option<String>,
    pub source: Option<String>,
    pub reference: Option<String>,
}

pub fn entries() -> Result<Vec<Entry>, String> {
    let root = mods_dir()?;
    let mut entries: Vec<_> = manifests()?
        .into_iter()
        .map(|installed| {
            let (source, reference) =
                match read_source_metadata(&root.join(&installed.name).join("source")) {
                    Ok((source, reference)) => (Some(source), reference),
                    Err(_) => (None, None),
                };
            Entry {
                name: installed.name,
                installed: Some(installed.version),
                latest: None,
                source,
                reference,
            }
        })
        .collect();
    for (name, source) in CATALOG.iter().copied() {
        if !entries.iter().any(|entry| entry.name == name) {
            entries.push(Entry {
                name: name.to_owned(),
                installed: None,
                latest: None,
                source: Some(source.to_owned()),
                reference: None,
            });
        }
    }
    entries.sort_by(|left, right| left.name.cmp(&right.name));
    let deadline = Instant::now() + LOOKUP_BUDGET;
    for batch in entries.chunks_mut(LOOKUP_CONCURRENCY) {
        if Instant::now() >= deadline {
            break;
        }
        std::thread::scope(|scope| {
            for entry in batch {
                if entry.source.is_some() {
                    scope.spawn(move || {
                        entry.latest = entry.source.as_deref().and_then(|source| {
                            latest_version(
                                &entry.name,
                                source,
                                entry.reference.as_deref(),
                                deadline,
                            )
                        });
                    });
                }
            }
        });
    }
    Ok(entries)
}

fn latest_version(
    name: &str,
    source: &str,
    reference: Option<&str>,
    deadline: Instant,
) -> Option<String> {
    let (owner, repo, _) = super::github_repository(source).ok()?;
    let mut url = Url::parse(&format!(
        "https://api.github.com/repos/{owner}/{repo}/contents/extension.toml"
    ))
    .ok()?;
    if let Some(reference) = reference {
        url.query_pairs_mut().append_pair("ref", reference);
    }
    let bytes = download::https(
        url.as_str(),
        MAX_MANIFEST_BYTES,
        deadline.saturating_duration_since(Instant::now()),
        Some("Accept: application/vnd.github.raw+json"),
    )
    .ok()?;
    let manifest = parse_manifest(std::str::from_utf8(&bytes).ok()?).ok()?;
    (manifest.name == name).then_some(manifest.version)
}
