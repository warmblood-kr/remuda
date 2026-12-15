//! Read published manifests from the same sources that mod install and update use.

use super::{
    artifact, manifests, mods_dir, parse_manifest, read_source_metadata, MAX_MANIFEST_BYTES,
};
use crate::distribution::download;
use std::time::{Duration, Instant};
use url::Url;

const LOOKUP_BUDGET: Duration = Duration::from_secs(4);
const LOOKUP_CONCURRENCY: usize = 4;

pub struct Entry {
    pub name: String,
    pub installed: Option<String>,
    pub latest: Option<String>,
    pub source: Option<String>,
    pub reference: Option<String>,
    pub channel: Option<&'static str>,
    migrating: bool,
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
        if self.migrating {
            return "package available";
        }
        if self.channel.is_some() {
            return if installed == latest {
                "current"
            } else if crate::distribution::is_newer(latest, installed) {
                "upgrade available"
            } else {
                "source older"
            };
        }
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
            let metadata = read_source_metadata(&root.join(&installed.name).join("source")).ok();
            let channel = metadata.as_ref().and_then(|source| {
                artifact::update_channel(source, &installed.name, None)
                    .ok()
                    .flatten()
            });
            let migrating =
                channel.is_some() && metadata.as_ref().is_some_and(|s| s.channel.is_none());
            let (source, reference, installed_commit) = metadata.map_or((None, None, None), |s| {
                (Some(s.repository), s.reference, s.commit)
            });
            Entry {
                name: installed.name,
                installed: Some(installed.version),
                latest: None,
                source,
                reference,
                channel: channel.map(artifact::Channel::name),
                migrating,
                installed_commit,
                latest_commit: None,
            }
        })
        .collect();
    if !entries.iter().any(|entry| entry.name == artifact::NAME) {
        entries.push(Entry {
            name: artifact::NAME.to_owned(),
            installed: None,
            latest: None,
            source: Some(artifact::REPOSITORY.to_owned()),
            reference: None,
            channel: Some("stable"),
            migrating: false,
            installed_commit: None,
            latest_commit: None,
        });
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
                        let release = match entry
                            .channel
                            .and_then(|value| artifact::Channel::parse(value).ok())
                        {
                            Some(channel) => artifact::lookup(
                                channel,
                                deadline.saturating_duration_since(Instant::now()),
                            )
                            .ok()
                            .map(|package| (package.version, Some(package.commit))),
                            None => entry.source.as_deref().and_then(|source| {
                                latest_release(
                                    &entry.name,
                                    source,
                                    entry.reference.as_deref(),
                                    deadline,
                                )
                            }),
                        };
                        if let Some((version, commit)) = release {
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
