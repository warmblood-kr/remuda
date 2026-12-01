//! Check session identities and team claims against observed catalogs.

/// Whether a previously selected session is still the same unique instance.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectionIdentity {
    Same,
    ChangedOrMissing,
    Ambiguous,
}

/// One snapshot: `index` is the first exact match, even with a missing instance.
/// `identity` is absent when either prior field is absent. Neither field
/// grants permission to operate on a session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SelectionReconciliation {
    pub index: Option<usize>,
    pub identity: Option<SelectionIdentity>,
}

/// Reconcile one prior selection with a single node's ordered snapshot.
/// Duplicate names remain ambiguous even when an exact row exists. This
/// classifies a snapshot; it neither validates trust nor pins later actions.
pub fn reconcile_selection<'a>(
    sessions: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
    selected_name: Option<&str>,
    selected_instance: Option<&str>,
) -> SelectionReconciliation {
    let Some(selected_name) = selected_name else {
        return SelectionReconciliation {
            index: None,
            identity: None,
        };
    };
    let (index, names) = locate_selection(
        sessions
            .into_iter()
            .map(|(name, instance)| (name, instance, ())),
        selected_name,
        selected_instance,
    );
    let identity = selected_instance.map(|_| {
        if names > 1 {
            SelectionIdentity::Ambiguous
        } else if index.is_some() {
            SelectionIdentity::Same
        } else {
            SelectionIdentity::ChangedOrMissing
        }
    });
    SelectionReconciliation {
        index: index.map(|(index, ())| index),
        identity,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnapshotFreshness {
    Fresh,
    Stale,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionAvailability {
    Live,
    Unavailable,
    Ended,
}

impl SessionAvailability {
    pub fn from_flags(alive: bool, unavailable: bool) -> Self {
        match (alive, unavailable) {
            (_, true) => Self::Unavailable,
            (true, false) => Self::Live,
            (false, false) => Self::Ended,
        }
    }
}

/// Interpretation of a selected instance against one admitted node's catalog.
/// This result does not authorize a request or pin a later action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectedSession {
    Current(usize),
    Unavailable(usize),
    Ended(usize),
    Stale,
    Missing,
    Replaced,
    Ambiguous(Option<usize>),
    Unbound,
}

/// Stale catalogs cannot report removal or replacement. A fresh catalog
/// distinguishes an absent name from a changed instance and returns its
/// current position only for a unique exact match.
pub fn observe_selection<'a>(
    freshness: SnapshotFreshness,
    sessions: impl IntoIterator<Item = (&'a str, Option<&'a str>, SessionAvailability)>,
    selected_name: &str,
    selected_instance: Option<&str>,
) -> SelectedSession {
    use SelectedSession::*;
    if freshness == SnapshotFreshness::Stale {
        return Stale;
    }
    let Some(instance) = selected_instance.filter(|instance| !instance.is_empty()) else {
        return Unbound;
    };
    let (exact, names) = locate_selection(sessions, selected_name, Some(instance));
    match (exact, names) {
        (exact, 2..) => Ambiguous(exact.map(|(index, _)| index)),
        (Some((index, SessionAvailability::Live)), _) => Current(index),
        (Some((index, SessionAvailability::Unavailable)), _) => Unavailable(index),
        (Some((index, SessionAvailability::Ended)), _) => Ended(index),
        (None, 0) => Missing,
        (None, _) => Replaced,
    }
}

pub fn observe_summary_selection(
    freshness: SnapshotFreshness,
    summaries: &[crate::session::registry::SessionSummary],
    name: &str,
    instance: Option<&str>,
) -> SelectedSession {
    observe_selection(
        freshness,
        summaries.iter().map(|row| {
            (
                row.name.as_str(),
                row.instance_id.as_deref(),
                SessionAvailability::from_flags(row.alive, row.unavailable),
            )
        }),
        name,
        instance,
    )
}

/// A team claim is displayable only against a different, authenticated node’s
/// current instance. The caller supplies an observation from that node.
pub fn remote_leader_is_current(
    claim: &crate::session::registry::RemoteTeamLeader,
    member_node: &str,
    observed_node: &str,
    observe: impl FnOnce(&str, &str) -> SelectedSession,
) -> bool {
    !member_node.is_empty()
        && member_node != observed_node
        && claim.node_fingerprint == observed_node
        && claim.validate().is_ok()
        && matches!(
            observe(&claim.leader.name, &claim.leader.instance_id),
            SelectedSession::Current(_)
        )
}

fn locate_selection<'a, T>(
    sessions: impl IntoIterator<Item = (&'a str, Option<&'a str>, T)>,
    selected_name: &str,
    selected_instance: Option<&str>,
) -> (Option<(usize, T)>, usize) {
    let mut exact = None;
    let mut names = 0;
    for (index, (name, instance, observation)) in sessions.into_iter().enumerate() {
        if name == selected_name {
            names += 1;
            if exact.is_none() && instance == selected_instance {
                exact = Some((index, observation));
            }
        }
    }
    (exact, names)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classify_selection<'a>(
        sessions: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
        name: &str,
        instance: &str,
    ) -> SelectionIdentity {
        reconcile_selection(sessions, Some(name), Some(instance))
            .identity
            .unwrap()
    }

    #[test]
    fn preserves_only_the_same_unique_instance() {
        let selected = [("other", Some("x")), ("shell", Some("one"))];
        assert_eq!(
            classify_selection(selected, "shell", "one"),
            SelectionIdentity::Same
        );
        assert_eq!(
            classify_selection(selected, "shell", "two"),
            SelectionIdentity::ChangedOrMissing
        );
        assert_eq!(
            classify_selection(selected, "missing", "one"),
            SelectionIdentity::ChangedOrMissing
        );
    }

    #[test]
    fn fresh_catalog_classifies_lifecycle_and_stale_catalog_cannot_replace() {
        use SelectedSession::*;
        use SessionAvailability::{Ended as EndedRow, Live, Unavailable as UnavailableRow};
        use SnapshotFreshness::{Fresh, Stale as StaleCatalog};

        let rows = [
            ("else", Some("e"), Live),
            ("shell", Some("old"), Live),
            ("dead", Some("d"), EndedRow),
            ("unavailable", Some("u"), UnavailableRow),
        ];
        assert_eq!(
            observe_selection(Fresh, rows, "shell", Some("old")),
            Current(1)
        );
        assert_eq!(observe_selection(Fresh, rows, "dead", Some("d")), Ended(2));
        assert_eq!(
            observe_selection(Fresh, rows, "unavailable", Some("u")),
            Unavailable(3)
        );
        assert_eq!(
            observe_selection(Fresh, rows, "shell", Some("new")),
            Replaced
        );
        assert_eq!(observe_selection(Fresh, rows, "gone", Some("old")), Missing);
        assert_eq!(observe_selection(Fresh, rows, "shell", Some("")), Unbound);
        assert_eq!(
            observe_selection(StaleCatalog, rows, "shell", Some("new")),
            Stale
        );
        assert_eq!(
            observe_selection(
                Fresh,
                rows.into_iter().chain([("shell", Some("duplicate"), Live)]),
                "shell",
                Some("old")
            ),
            Ambiguous(Some(1))
        );
    }

    #[test]
    fn duplicate_names_and_unknown_instance_never_match() {
        let duplicates = [("shell", Some("one")), ("shell", Some("two"))];
        assert_eq!(
            classify_selection(duplicates, "shell", "one"),
            SelectionIdentity::Ambiguous
        );
        assert_eq!(
            classify_selection([("shell", None)], "shell", "one"),
            SelectionIdentity::ChangedOrMissing
        );
    }
    #[test]
    fn reconcile_retains_first_exact_index_and_classifies_duplicates() {
        let rows = [
            ("else", Some("e")),
            ("shell", Some("old")),
            ("shell", Some("old")),
        ];
        assert_eq!(
            reconcile_selection(rows, Some("shell"), Some("old")),
            SelectionReconciliation {
                index: Some(1),
                identity: Some(SelectionIdentity::Ambiguous)
            }
        );
        assert_eq!(
            reconcile_selection(rows, Some("shell"), Some("new")),
            SelectionReconciliation {
                index: None,
                identity: Some(SelectionIdentity::Ambiguous)
            }
        );
    }

    #[test]
    fn absent_previous_fields_keep_existing_selection_semantics() {
        let rows = [("other", None), ("shell", None), ("shell", Some("one"))];
        assert_eq!(
            reconcile_selection(rows, None, Some("one")),
            SelectionReconciliation {
                index: None,
                identity: None
            }
        );
        assert_eq!(
            reconcile_selection(rows, Some("shell"), None),
            SelectionReconciliation {
                index: Some(1),
                identity: None
            }
        );
        assert_eq!(
            reconcile_selection(rows, Some("missing"), None),
            SelectionReconciliation {
                index: None,
                identity: None
            }
        );
        assert_eq!(
            reconcile_selection([("shell", Some(""))], Some("shell"), Some("")),
            SelectionReconciliation {
                index: Some(0),
                identity: Some(SelectionIdentity::Same)
            }
        );
    }
}
