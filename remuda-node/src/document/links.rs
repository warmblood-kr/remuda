use crate::terminal::links::Target;
use std::ops::Range;

pub(super) fn in_plain_text(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let separator = |ch: char| ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '`');
    let mut offset = 0;
    text.split_inclusive(separator).filter_map(move |word| {
        let start = offset;
        offset += word.len();
        let word = word.trim_end_matches(separator);
        let candidate = word.trim_start_matches(['(', '[', '\'', '“', '‘']);
        let prefix = word.len() - candidate.len();
        let uri = trim_sentence_end(candidate);
        matches!(Target::parse(uri), Some(Target::Drive(_) | Target::Web(_)))
            .then_some(start + prefix..start + prefix + uri.len())
    })
}

fn trim_sentence_end(mut uri: &str) -> &str {
    loop {
        uri = uri.trim_end_matches(['.', ',', '!', '?', ':', ';', '\'', '”', '’']);
        let (open, close) = match uri.as_bytes().last() {
            Some(b')') => (b'(', b')'),
            Some(b']') => (b'[', b']'),
            _ => return uri,
        };
        if uri.bytes().filter(|&ch| ch == close).count()
            <= uri.bytes().filter(|&ch| ch == open).count()
        {
            return uri;
        }
        uri = &uri[..uri.len() - 1];
    }
}

/// Mail has no document origin. Only explicit VFS links identify documents.
pub fn in_message(body: &str) -> Vec<String> {
    const MAX_LINKS: usize = 16;
    let mut links = Vec::new();
    for word in body.split(|ch: char| {
        ch.is_whitespace() || matches!(ch, '<' | '>' | '(' | ')' | '[' | ']' | '`' | '"' | '\'')
    }) {
        let uri = word.trim_end_matches([',', '.', '!', '?']);
        if !matches!(Target::parse(uri), Some(Target::Drive(_))) {
            continue;
        }
        if !links.iter().any(|link| link == uri) {
            links.push(uri.to_owned());
        }
        if links.len() == MAX_LINKS {
            break;
        }
    }
    links
}

#[cfg(test)]
#[test]
fn explicit_mail_links_keep_the_authority_and_exclude_external_targets() {
    let body = "See [Design](remuda://team/pilot/plan.md). Also <remuda:///notes.md>, remuda:///notes.md. \
        Skip https://example.org, file:///private/document.md, and remuda:///../escape.md.";
    assert_eq!(
        in_message(body),
        ["remuda://team/pilot/plan.md", "remuda:///notes.md"]
    );
}
