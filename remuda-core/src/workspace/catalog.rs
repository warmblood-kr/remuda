//! Last observed workspace catalog, independent of polling and presentation.

use crate::session::identity::{remote_leader_is_current, SelectedSession, SnapshotFreshness};
use crate::session::registry::RemoteTeamLeader;

/// Exact ephemeral session instance in a workspace. A durable Inbox thread
/// has its own identity and may outlive this selection.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Selection {
    /// Paired workspaces pin a fingerprint even for the node at the tree root.
    pub peer: Option<String>,
    pub name: String,
    pub instance: String,
}

/// Resolve a remote team leader against the primary and peer catalogs.
///
/// Include all matching catalog sources, even unusable ones. A duplicate
/// fingerprint makes the relationship ambiguous. The caller determines which
/// observations are current and usable.
pub fn remote_leader_source<'a, Source>(
    claim: &RemoteTeamLeader,
    member_node: &str,
    sources: impl IntoIterator<Item = (&'a str, Source)>,
    observe: impl FnOnce(&Source, &str, &str) -> SelectedSession,
) -> Option<Source> {
    let mut matching = sources
        .into_iter()
        .filter(|(node, _)| *node == claim.node_fingerprint);
    let (node, source) = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    remote_leader_is_current(claim, member_node, node, |name, instance| {
        observe(&source, name, instance)
    })
    .then_some(source)
}

/// A failed refresh keeps the old rows for display but withdraws their authority.
pub struct CatalogSnapshot<Row> {
    rows: Vec<Row>,
    current: bool,
}

impl<Row> Default for CatalogSnapshot<Row> {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            current: false,
        }
    }
}

impl<Row> CatalogSnapshot<Row> {
    pub fn new(rows: Vec<Row>) -> Self {
        Self {
            rows,
            current: true,
        }
    }

    pub fn replace(&mut self, rows: Vec<Row>) {
        self.rows = rows;
        self.current = true;
    }

    pub fn mark_stale(&mut self) {
        self.current = false;
    }

    /// Apply a completed load, retaining successful rows across failures.
    pub fn observe<Error>(&mut self, result: Result<Vec<Row>, Error>) -> Result<(), Error> {
        match result {
            Ok(rows) => {
                self.replace(rows);
                Ok(())
            }
            Err(error) => {
                self.mark_stale();
                Err(error)
            }
        }
    }

    pub fn is_current(&self) -> bool {
        self.current
    }

    pub fn freshness(&self) -> SnapshotFreshness {
        if self.is_current() {
            SnapshotFreshness::Fresh
        } else {
            SnapshotFreshness::Stale
        }
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// Apply presentation changes without certifying a new observation.
    pub fn presentation_rows_mut(&mut self) -> &mut Vec<Row> {
        &mut self.rows
    }
}

impl<Row> std::ops::Deref for CatalogSnapshot<Row> {
    type Target = [Row];

    fn deref(&self) -> &Self::Target {
        self.rows()
    }
}

#[cfg(test)]
mod tests {
    use super::CatalogSnapshot;

    #[test]
    fn remote_team_leader_requires_one_current_source_and_recovers() {
        use crate::session::identity::SelectedSession;
        use crate::session::registry::{RemoteTeamLeader, TeamLeader};

        const PRIMARY: &str = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        const PEER: &str = "SHA256:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA";
        let claim = RemoteTeamLeader {
            node_fingerprint: PEER.into(),
            leader: TeamLeader {
                name: "studio".into(),
                instance_id: "original".into(),
            },
        };
        let sources = [(PRIMARY, 1), (PEER, 2)];
        let observe = |source: &u8, name: &str, instance: &str| {
            assert_eq!((*source, name, instance), (2, "studio", "original"));
            SelectedSession::Current(0)
        };

        assert_eq!(
            super::remote_leader_source(&claim, PRIMARY, sources, observe),
            Some(2)
        );
        assert_eq!(
            super::remote_leader_source(&claim, PRIMARY, [(PEER, 2), (PEER, 3)], |_, _, _| {
                panic!("ambiguous sources must not be observed")
            }),
            None
        );
        assert_eq!(
            super::remote_leader_source(&claim, PEER, sources, |_, _, _| {
                panic!("a same-node claim must not be observed")
            }),
            None
        );
        for unavailable in [
            SelectedSession::Stale,
            SelectedSession::Replaced,
            SelectedSession::Unavailable(0),
        ] {
            assert_eq!(
                super::remote_leader_source(&claim, PRIMARY, sources, |_, _, _| unavailable),
                None
            );
        }
        assert_eq!(
            super::remote_leader_source(&claim, PRIMARY, sources, observe),
            Some(2)
        );
    }

    #[test]
    fn failure_retains_display_rows_and_only_a_new_observation_restores_authority() {
        let mut catalog = CatalogSnapshot::default();
        assert!(!catalog.is_current());
        catalog.replace(vec!["first", "second"]);
        assert_eq!(catalog.observe(Err("timeout")), Err("timeout"));
        assert!(!catalog.is_current());
        assert_eq!(catalog.rows(), ["first", "second"]);
        catalog.presentation_rows_mut().reverse();
        assert!(!catalog.is_current());
        assert_eq!(catalog.rows(), ["second", "first"]);
        catalog.observe(Ok::<_, &str>(vec![])).unwrap();
        assert!(catalog.is_current());
        assert!(catalog.rows().is_empty());
    }
}
