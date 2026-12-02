use remuda::terminal::links::Target;

/// Mail has no document origin. Only explicit VFS links identify documents.
pub(super) fn document_links(body: &str) -> Vec<String> {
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
        document_links(body),
        ["remuda://team/pilot/plan.md", "remuda:///notes.md"]
    );
}
