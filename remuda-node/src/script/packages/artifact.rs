//! Release source for the official Butler mod. Git remains the source for
//! explicitly pinned refs and repositories without a registered release source.

use super::{github_sha, SourceMetadata};
use crate::distribution::{download, is_newer, update_progress};
use flate2::read::MultiGzDecoder;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::path::Path;
use std::time::Duration;

pub(super) const NAME: &str = "butler";
pub(super) const REPOSITORY: &str = "warmblood-kr/remuda-butler";
const API: &str = "https://api.github.com/repos/warmblood-kr/remuda-butler/releases";
const MAX_RELEASE_BYTES: u64 = 512 * 1024;
const MAX_DOWNLOAD_BYTES: u64 = 8 * 1024 * 1024;
const MAX_EXTRACTED_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ENTRIES: usize = 1024;
const RELEASE_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Channel {
    Stable,
    Nightly,
}

impl Channel {
    pub(super) fn parse(value: &str) -> Result<Self, String> {
        match value {
            "stable" => Ok(Self::Stable),
            "nightly" => Ok(Self::Nightly),
            _ => Err(format!(
                "unknown mod channel {value:?}; choose stable or nightly"
            )),
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Nightly => "nightly",
        }
    }
}

pub(super) fn official(repository: &str) -> bool {
    repository.eq_ignore_ascii_case(REPOSITORY)
}

pub(super) fn update_channel(
    source: &SourceMetadata,
    installed: &str,
    requested: Option<Channel>,
) -> Result<Option<Channel>, String> {
    let eligible = installed == NAME && official(&source.repository) && source.reference.is_none();
    if requested.is_some() && !eligible {
        return Err("--channel requires an unpinned install of the official Butler repository; use mod install with --force to change its source".into());
    }
    Ok(eligible.then(|| requested.or(source.channel).unwrap_or(Channel::Nightly)))
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    target_commitish: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    state: String,
    size: u64,
    digest: Option<String>,
}

pub(super) struct Package {
    pub(super) version: String,
    pub(super) commit: String,
    url: String,
    size: u64,
    pub(super) digest: String,
}

pub(super) fn lookup(channel: Channel, timeout: Duration) -> Result<Package, String> {
    let suffix = match channel {
        Channel::Stable => "/latest",
        Channel::Nightly => "?per_page=20",
    };
    let bytes = download::https(
        &format!("{API}{suffix}"),
        MAX_RELEASE_BYTES,
        timeout,
        Some("Accept: application/vnd.github+json"),
    )?;
    select_package(&bytes, channel).map_err(|error| format!("Butler {}: {error}", channel.name()))
}

pub(super) fn fetch_exact(channel: Channel, version: &str) -> Result<Package, String> {
    let version =
        valid_version(version, channel).ok_or("invalid Butler release for this channel")?;
    let bytes = download::https(
        &format!("{API}/tags/butler-v{version}"),
        MAX_RELEASE_BYTES,
        RELEASE_TIMEOUT,
        Some("Accept: application/vnd.github+json"),
    )?;
    select_exact_package(&bytes, channel, version)
}

fn select_exact_package(bytes: &[u8], channel: Channel, wanted: &str) -> Result<Package, String> {
    let release: Release = serde_json::from_slice(bytes)
        .map_err(|error| format!("invalid release metadata: {error}"))?;
    if release.draft
        || release.prerelease != (channel == Channel::Nightly)
        || release.tag_name.strip_prefix("butler-v") != Some(wanted)
    {
        return Err("release metadata does not match the requested Butler version".into());
    }
    checked_package(wanted.to_owned(), release, channel)
}

fn select_package(bytes: &[u8], channel: Channel) -> Result<Package, String> {
    let releases = match channel {
        Channel::Stable => serde_json::from_slice(bytes).map(|release| vec![release]),
        Channel::Nightly => serde_json::from_slice::<Vec<Release>>(bytes),
    }
    .map_err(|error| format!("invalid release metadata: {error}"))?;
    let candidate = releases
        .into_iter()
        .filter_map(|release| {
            let tag = release.tag_name.strip_prefix("butler-v")?;
            let version = valid_version(tag, channel)?.to_owned();
            (!release.draft && release.prerelease == (channel == Channel::Nightly))
                .then_some((version, release))
        })
        .reduce(|current, next| {
            if is_newer(&next.0, &current.0) {
                next
            } else {
                current
            }
        })
        .ok_or("no published package")?;
    let (version, release) = candidate;
    checked_package(version, release, channel)
}

fn checked_package(version: String, release: Release, channel: Channel) -> Result<Package, String> {
    if !github_sha(&release.target_commitish)
        || (channel == Channel::Nightly && !version.ends_with(&release.target_commitish[..7]))
    {
        return Err("release does not identify its source commit".into());
    }
    let name = format!("remuda-butler-{version}.tar.gz");
    let asset = release
        .assets
        .into_iter()
        .find(|asset| asset.name == name && asset.state == "uploaded")
        .ok_or("release has no Butler runtime archive")?;
    let digest = asset
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .filter(|digest| digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or("runtime archive has no SHA-256 digest")?;
    if asset.size == 0 || asset.size > MAX_DOWNLOAD_BYTES {
        return Err("runtime archive exceeds its download limit or is empty".into());
    }
    Ok(Package {
        url: format!(
            "https://github.com/{REPOSITORY}/releases/download/{}/{name}",
            release.tag_name
        ),
        version,
        commit: release.target_commitish,
        size: asset.size,
        digest: digest.to_owned(),
    })
}

fn valid_version(version: &str, channel: Channel) -> Option<&str> {
    let (base, nightly) = match channel {
        Channel::Stable => (version, None),
        Channel::Nightly => {
            let (base, suffix) = version.split_once("-nightly.")?;
            (base, Some(suffix.split_once('.')?))
        }
    };
    let fields: Vec<_> = base.split('.').collect();
    if fields.len() != 3
        || !fields.iter().all(|field| {
            field.parse::<u64>().is_ok() && field.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        return None;
    }
    if let Some((stamp, sha)) = nightly {
        if stamp.len() != 14
            || !stamp.bytes().all(|byte| byte.is_ascii_digit())
            || sha.len() != 7
            || !sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return None;
        }
    }
    Some(version)
}

impl Package {
    pub(super) fn download_into(&self, root: &Path) -> Result<(), String> {
        let bytes = download::package(&self.url, self.size, DOWNLOAD_TIMEOUT, Some(self.size))?;
        update_progress::report("verifying");
        self.unpack(&bytes, root)
    }

    fn unpack(&self, bytes: &[u8], root: &Path) -> Result<(), String> {
        if bytes.len() as u64 != self.size
            || !format!("{:x}", Sha256::digest(bytes)).eq_ignore_ascii_case(&self.digest)
        {
            return Err("Butler package size or SHA-256 does not match the release".into());
        }
        update_progress::report("installing");
        extract(bytes, root).map_err(|error| format!("cannot unpack Butler package: {error}"))
    }
}

fn extract(bytes: &[u8], root: &Path) -> io::Result<()> {
    let mut tar_bytes = Vec::new();
    MultiGzDecoder::new(bytes)
        .take(MAX_EXTRACTED_BYTES + 1)
        .read_to_end(&mut tar_bytes)?;
    if tar_bytes.len() as u64 > MAX_EXTRACTED_BYTES {
        return Err(invalid_archive("uncompressed package exceeds size limit"));
    }
    let mut archive = tar::Archive::new(tar_bytes.as_slice());
    for (index, entry) in archive.entries()?.enumerate() {
        if index >= MAX_ENTRIES {
            return Err(invalid_archive("too many package entries"));
        }
        let mut entry = entry?;
        let path_bytes = entry.path_bytes();
        let path = std::str::from_utf8(&path_bytes)
            .map_err(|_| invalid_archive("invalid package path encoding"))?;
        let path = path.strip_suffix('/').unwrap_or(path);
        let kind = entry.header().entry_type();
        if !package_path(path, kind.is_dir()) {
            return Err(invalid_archive("unexpected package path"));
        }
        let output = root.join(path);
        if kind.is_dir() {
            fs::create_dir_all(output)?;
        } else if kind == tar::EntryType::Regular {
            fs::create_dir_all(output.parent().expect("validated package path"))?;
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(output)?;
            if io::copy(&mut entry, &mut file)? != entry.size() {
                return Err(invalid_archive("truncated package entry"));
            }
        } else {
            return Err(invalid_archive(
                "package entries must be directories or regular files",
            ));
        }
    }
    Ok(())
}

fn package_path(path: &str, directory: bool) -> bool {
    if !path.split('/').all(|part| {
        !part.is_empty()
            && !part.ends_with('.')
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-.".contains(&byte))
    }) {
        return false;
    }
    if directory {
        return path == "packages"
            || path == "packages/butler"
            || path.starts_with("packages/butler/");
    }
    matches!(path, "extension.toml" | "LICENSE") || path.starts_with("packages/butler/")
}

fn invalid_archive(error: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

pub(super) fn fetch(channel: Channel) -> Result<Package, String> {
    lookup(channel, RELEASE_TIMEOUT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packages::{temporary_path, StagingDir};
    use flate2::{write::GzEncoder, Compression};
    use serde_json::{json, Value};

    const COMMIT: &str = "a123456789abcdef0123456789abcdef01234567";

    fn release(version: &str, prerelease: bool) -> Value {
        json!({
            "tag_name": format!("butler-v{version}"),
            "target_commitish": COMMIT, "draft": false, "prerelease": prerelease,
            "assets": [{
                "name": format!("remuda-butler-{version}.tar.gz"),
                "size": 123, "state": "uploaded", "digest": format!("sha256:{}", "a".repeat(64))
            }]
        })
    }

    #[test]
    fn selects_the_latest_release_for_the_requested_channel() {
        let stable = release("0.1.0", false);
        let stable_package =
            select_package(&stable.to_string().into_bytes(), Channel::Stable).unwrap();
        assert_eq!(stable_package.version, "0.1.0");
        assert_eq!(stable_package.commit, COMMIT);
        let newest = "0.1.0-nightly.20261215015900.a123456";
        let mut draft = release("0.1.0-nightly.20261216015900.a123456", true);
        draft["draft"] = true.into();
        let releases = json!([
            draft,
            stable,
            release("0.1.0-nightly.20261214015900.a123456", true),
            release(newest, true),
        ]);
        let package = select_package(&releases.to_string().into_bytes(), Channel::Nightly).unwrap();
        assert_eq!(package.version, newest);
        assert!(package
            .url
            .starts_with("https://github.com/warmblood-kr/remuda-butler/"));
    }

    #[test]
    fn a_pinned_response_must_identify_the_requested_release() {
        let wanted = "0.1.0-nightly.20261214015900.a123456";
        let different = release("0.1.0-nightly.20261215015900.a123456", true);
        let bytes = different.to_string();
        assert!(select_exact_package(bytes.as_bytes(), Channel::Nightly, wanted).is_err());
        let matching = release(wanted, true).to_string();
        let package = select_exact_package(matching.as_bytes(), Channel::Nightly, wanted).unwrap();
        assert_eq!(package.version, wanted);
    }

    #[test]
    fn rejects_unverified_release_metadata() {
        let mut candidate = release("0.1.0", false);
        candidate["assets"][0]["digest"] = Value::Null;
        assert!(select_package(candidate.to_string().as_bytes(), Channel::Stable).is_err());
        let mut candidate = release("0.1.0", false);
        candidate["target_commitish"] = "main".into();
        assert!(select_package(candidate.to_string().as_bytes(), Channel::Stable).is_err());
    }

    #[test]
    fn unpinned_git_installs_migrate_and_pinned_refs_remain_git() {
        let mut source = SourceMetadata {
            repository: REPOSITORY.to_owned(),
            reference: None,
            commit: Some(COMMIT.to_owned()),
            channel: None,
        };
        assert!(update_channel(&source, NAME, None).unwrap() == Some(Channel::Nightly));
        source.channel = Some(Channel::Stable);
        assert!(update_channel(&source, NAME, None).unwrap() == Some(Channel::Stable));
        source.channel = None;
        source.reference = Some("main".into());
        assert!(update_channel(&source, NAME, None).unwrap().is_none());
        assert!(update_channel(&source, NAME, Some(Channel::Stable)).is_err());
    }

    fn archive(path: &str, kind: tar::EntryType) -> Vec<u8> {
        let gzip = GzEncoder::new(Vec::new(), Compression::fast());
        let mut writer = tar::Builder::new(gzip);
        let mut header = tar::Header::new_ustar();
        let content = b"return true";
        header.set_entry_type(kind);
        header.set_size(if kind.is_file() {
            content.len() as u64
        } else {
            0
        });
        if kind.is_symlink() {
            header.set_link_name("../outside").unwrap();
        }
        // Raw header path allows a rejected input without the builder's own checks.
        header.as_mut_bytes()[..path.len()].copy_from_slice(path.as_bytes());
        header.set_cksum();
        if kind.is_file() {
            writer.append(&header, &content[..]).unwrap();
        } else {
            writer.append(&header, io::empty()).unwrap();
        }
        writer.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn extracts_only_verified_regular_files_into_staging() {
        let staging = StagingDir::create(temporary_path("artifact-test").unwrap());
        let archived = archive("packages/butler/init.lua", tar::EntryType::Regular);
        let mut package = Package {
            version: String::new(),
            commit: String::new(),
            url: String::new(),
            size: archived.len() as u64,
            digest: "wrong".into(),
        };
        assert!(package.unpack(&archived, staging.path()).is_err());
        let output = staging.path().join("packages/butler/init.lua");
        assert!(!output.exists());
        assert!(extract(
            &archive("packages/butler/../outside", tar::EntryType::Regular),
            staging.path()
        )
        .is_err());
        assert!(extract(
            &archive("packages/butler/init.lua", tar::EntryType::Symlink),
            staging.path()
        )
        .is_err());
        package.digest = format!("{:x}", Sha256::digest(&archived));
        package.unpack(&archived, staging.path()).unwrap();
        assert_eq!(fs::read(output).unwrap(), b"return true");
    }
}
