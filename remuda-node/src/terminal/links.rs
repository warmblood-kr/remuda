//! Portable targets for terminal output and viewers.

use percent_encoding::percent_decode_str;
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
}

impl DriveLink {
    pub fn uri(&self) -> String {
        VfsUri::format(
            self.document.cluster.as_deref().unwrap_or(""),
            &self.document.path,
        )
    }
}

pub(crate) fn decoded_path<'a>(segments: impl Iterator<Item = &'a str>) -> Option<String> {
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
        if uri.len() > 2048 || uri.contains(';') || uri.chars().any(char::is_control) {
            return None;
        }
        if uri.starts_with("remuda://") {
            let (address, fragment) = uri
                .split_once('#')
                .map_or((uri, None), |(address, fragment)| (address, Some(fragment)));
            let mut document = VfsUri::parse(address).ok()?;
            document.path = decoded_path(document.path.split('/'))?;
            return Some(Self::Drive(DriveLink {
                document,
                fragment: fragment.map(str::to_owned),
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
        let Some(Target::Drive(DriveLink { document, fragment })) =
            Target::parse("remuda://team/docs/guide.md")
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

#[cfg(test)]
#[test]
fn osc_targets_follow_their_cells_through_overwrite_and_scrollback() {
    let uri = "remuda:///guide.md";
    let mut parser = vt100::Parser::new(2, 10, 3);
    parser.process(format!("\x1b]8;;{uri}\x1b\\AB\x1b]8;;\x1b\\C").as_bytes());
    assert_eq!(parser.screen().cell(0, 0).unwrap().hyperlink(), Some(uri));
    assert_eq!(parser.screen().cell(0, 2).unwrap().hyperlink(), None);
    parser.process(b"\rX\r\n\r\n");
    parser.screen_mut().set_scrollback(1);
    let overwritten = parser.screen().cell(0, 0).unwrap();
    assert_eq!(overwritten.contents(), "X");
    assert_eq!(overwritten.hyperlink(), None);
    assert_eq!(parser.screen().cell(0, 1).unwrap().hyperlink(), Some(uri));
}
