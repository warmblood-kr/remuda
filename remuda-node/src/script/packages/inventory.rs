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
    installed_commit: Option<String>,
    latest_commit: Option<String>,
}

impl Entry {
    pub fn status(&self) -> &'static str {
        let Some(latest) = self.latest.as_deref() else {
            return if self.source.is_some() {
                "unavailable"
            } else {
                "untracked"
            };
        };
        let Some(installed) = self.installed.as_deref() else {
            return "installable";
        };
        match (&self.installed_commit, &self.latest_commit) {
            (Some(current), Some(upstream)) if current.eq_ignore_ascii_case(upstream) => "current",
            (Some(_), Some(_)) if crate::distribution::is_newer(installed, latest) => {
                "source older"
            }
            (Some(_), Some(_)) => "upgrade available",
            _ if crate::distribution::is_newer(latest, installed) => "upgrade available",
            _ => "revision unknown",
        }
    }
}

pub fn entries() -> Result<Vec<Entry>, String> {
    let root = mods_dir()?;
    let mut entries: Vec<_> = manifests()?
        .into_iter()
        .map(|installed| {
            let (source, reference, installed_commit) =
                match read_source_metadata(&root.join(&installed.name).join("source")) {
                    Ok(source) => (Some(source.repository), source.reference, source.commit),
                    Err(_) => (None, None, None),
                };
            Entry {
                name: installed.name,
                installed: Some(installed.version),
                latest: None,
                source,
                reference,
                installed_commit,
                latest_commit: None,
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
                installed_commit: None,
                latest_commit: None,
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
                        if let Some((version, commit)) =
                            entry.source.as_deref().and_then(|source| {
                                latest_release(
                                    &entry.name,
                                    source,
                                    entry.reference.as_deref(),
                                    deadline,
                                )
                            })
                        {
                            entry.latest = Some(version);
                            entry.latest_commit = commit;
                        }
                    });
                }
            }
        });
    }
    Ok(entries)
}

fn latest_release(
    name: &str,
    source: &str,
    reference: Option<&str>,
    deadline: Instant,
) -> Option<(String, Option<String>)> {
    let (owner, repo, _) = super::github_repository(source).ok()?;
    let api = format!("https://api.github.com/repos/{owner}/{repo}");
    let commit = upstream_commit(&api, reference.unwrap_or("HEAD"), deadline);
    let mut url = Url::parse(&format!("{api}/contents/extension.toml")).ok()?;
    if let Some(reference) = commit.as_deref().or(reference) {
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
    (manifest.name == name).then_some((manifest.version, commit))
}

fn upstream_commit(api: &str, reference: &str, deadline: Instant) -> Option<String> {
    let mut url = Url::parse(&format!("{api}/commits")).ok()?;
    url.path_segments_mut().ok()?.push(reference);
    let bytes = download::https(
        url.as_str(),
        128,
        deadline.saturating_duration_since(Instant::now()),
        Some("Accept: application/vnd.github.sha"),
    )
    .ok()?;
    let sha = std::str::from_utf8(&bytes).ok()?.trim();
    super::github_sha(sha).then(|| sha.to_owned())
}
