//! Last observed workspace catalog, independent of polling and presentation.

use crate::session::identity::SnapshotFreshness;

/// Exact ephemeral session instance in a workspace. A durable Inbox thread
/// has its own identity and may outlive this selection.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Selection {
    /// Paired workspaces pin a fingerprint even for the node at the tree root.
    pub peer: Option<String>,
    pub name: String,
    pub instance: String,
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
