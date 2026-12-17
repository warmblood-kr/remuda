//! Portable targets for terminal output and viewers.

use crate::drive_chunk::EvidenceDigest;
use percent_encoding::{percent_decode_str, utf8_percent_encode, NON_ALPHANUMERIC};
use remuda_core::drive::{validate_path, VfsUri};

#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    Drive(DriveLink),
    Web(url::Url),
    File(url::Url),
}

/// A Drive document address and its optional position within the document.
#[derive(Debug, PartialEq, Eq)]
pub struct DriveLink {
    pub document: VfsUri,
    pub fragment: Option<String>,
    pub evidence: Option<EvidenceDigest>,
}

impl DriveLink {
    pub fn uri(&self) -> String {
        VfsUri::format(
            self.document.cluster.as_deref().unwrap_or(""),
            &self.document.path,
        )
    }

    /// Serialize a link for sharing, with pathname delimiters escaped.
    pub fn share_uri(&self) -> String {
        const PATH_SEGMENT: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
            .remove(b'.')
            .remove(b'-')
            .remove(b'_')
            .remove(b'~');
        let path = self
            .document
            .path
            .split('/')
            .map(|part| utf8_percent_encode(part, PATH_SEGMENT).to_string())
            .collect::<Vec<_>>()
            .join("/");
        let mut uri = VfsUri::format(self.document.cluster.as_deref().unwrap_or(""), &path);
        if let Some(evidence) = &self.evidence {
            uri.push_str("?sha256=");
            uri.push_str(evidence.as_str());
        }
        if let Some(fragment) = &self.fragment {
            uri.push('#');
            uri.push_str(fragment);
        }
        uri
    }
}

pub fn decoded_path<'a>(segments: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut path = String::new();
    for segment in segments {
        let segment = percent_decode_str(segment).decode_utf8().ok()?;
        if segment.is_empty() || segment.contains('/') {
            return None;
        }
        if !path.is_empty() {
            path.push('/');
        }
        path.push_str(&segment);
    }
    validate_path(&path).ok()?;
    Some(path)
}

impl Target {
    pub fn parse(uri: &str) -> Option<Self> {
        let max_len = if uri.starts_with("remuda://") {
            4096
        } else {
            2048
        };
        if uri.len() > max_len || uri.contains(';') || uri.chars().any(char::is_control) {
            return None;
        }
        if uri.starts_with("remuda://") {
            let (address, fragment) = uri
                .split_once('#')
                .map_or((uri, None), |(address, fragment)| (address, Some(fragment)));
            let (address, evidence) = match address.split_once("?sha256=") {
                Some((address, digest)) => (address, Some(EvidenceDigest::parse(digest)?)),
                None => (address, None),
            };
            let (cluster, path) = address.strip_prefix("remuda://")?.split_once('/')?;
            let path = decoded_path(path.split('/'))?;
            let document = VfsUri::parse(&VfsUri::format(cluster, &path)).ok()?;
            return Some(Self::Drive(DriveLink {
                document,
                fragment: fragment.map(str::to_owned),
                evidence,
            }));
        }
        if uri.starts_with("file://") {
            let url = url::Url::parse(uri).ok()?;
            return (url.host().is_none()
                && url.path().starts_with('/')
                && url.query().is_none()
                && url.fragment().is_none())
            .then_some(Self::File(url));
        }
        if !(uri.starts_with("https://") || uri.starts_with("http://"))
            || uri.chars().any(|ch| ch.is_whitespace() || ch == '\\')
        {
            return None;
        }
        let url = url::Url::parse(uri).ok()?;
        (url.host().is_some() && url.username().is_empty() && url.password().is_none())
            .then_some(Self::Web(url))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_target_preserves_cluster_authority() {
        let Some(Target::Drive(DriveLink {
            document, fragment, ..
        })) = Target::parse("remuda://team/docs/guide.md")
        else {
            panic!("expected Drive target");
        };
        assert_eq!(document.path, "docs/guide.md");
        assert!(document.check_cluster("team").is_ok());
        assert!(document.check_cluster("other").is_err());
        assert!(fragment.is_none());
    }

    #[test]
    fn drive_link_separates_fragments_from_escaped_filename_characters() {
        let Some(Target::Drive(link)) =
            Target::parse("remuda://team/reports/issue%232.html#next%20steps")
        else {
            panic!("expected Drive target");
        };
        assert_eq!(link.uri(), "remuda://team/reports/issue#2.html");
        assert_eq!(link.fragment.as_deref(), Some("next%20steps"));
        assert!(Target::parse("remuda:///reports/%2e%2e/private.html#section").is_none());
        assert!(Target::parse("remuda:///reports/a%2fb.html#section").is_none());
    }

    #[test]
    fn evidence_links_round_trip_path_digest_and_anchor() {
        let digest = "ab".repeat(32);
        let uri = format!("remuda://team/reports/file%3Fsha256%3Ddraft.html?sha256={digest}#notes");
        let Some(Target::Drive(link)) = Target::parse(&uri) else {
            panic!("expected an evidence link");
        };
        assert_eq!(link.uri(), "remuda://team/reports/file?sha256=draft.html");
        assert_eq!(link.fragment.as_deref(), Some("notes"));
        assert_eq!(link.evidence.as_ref().unwrap().as_str(), digest);
        assert_eq!(Target::parse(&link.share_uri()), Some(Target::Drive(link)));
        assert!(Target::parse("remuda:///file.html?sha256=bad").is_none());
        assert!(Target::parse(&format!("{uri}?sha256=bad")).is_some());
        assert!(Target::parse(&format!(
            "remuda:///file.html?sha256={digest}?sha256={digest}"
        ))
        .is_none());
    }

    #[test]
    fn copied_evidence_can_address_a_long_encoded_drive_path() {
        let component = "한".repeat(80);
        let document = VfsUri::parse(&format!(
            "remuda:///{component}/{component}/{component}/{component}.md"
        ))
        .unwrap();
        let link = DriveLink {
            document,
            fragment: None,
            evidence: EvidenceDigest::parse(&"a".repeat(64)),
        };
        assert!(link.share_uri().len() > 2048);
        assert_eq!(Target::parse(&link.share_uri()), Some(Target::Drive(link)));
    }

    #[test]
    fn file_targets_are_explicit_and_have_no_network_authority() {
        assert!(matches!(
            Target::parse("file:///tmp/a%20file.md"),
            Some(Target::File(_))
        ));
        assert!(Target::parse("file://another-host/tmp/file.md").is_none());
        assert!(Target::parse("/tmp/file.md").is_none());
    }

    #[test]
    fn web_target_preserves_document_anchor() {
        let Some(Target::Web(url)) = Target::parse("https://example.org/guide#keyboard") else {
            panic!("expected web target");
        };
        assert_eq!(url.fragment(), Some("keyboard"));
    }
}
