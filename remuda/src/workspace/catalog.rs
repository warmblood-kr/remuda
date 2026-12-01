//! Lifetime of accepted remote session lists, shared by workspace views.

pub mod remote;

use remuda_core::session::identity::SnapshotFreshness;
pub use remuda_core::workspace::catalog::CatalogSnapshot;
use std::ops::Deref;
use std::time::{Duration, Instant, SystemTime};

/// Maximum age of an accepted remote List, including during later refreshes.
pub const REMOTE_RETENTION: Duration = Duration::from_secs(180);

pub struct ObservedCatalog<Row> {
    snapshot: CatalogSnapshot<Row>,
    observed_at: Option<(Instant, SystemTime)>,
}

impl<Row> Default for ObservedCatalog<Row> {
    fn default() -> Self {
        Self {
            snapshot: CatalogSnapshot::default(),
            observed_at: None,
        }
    }
}

impl<Row> ObservedCatalog<Row> {
    /// Only an accepted catalog response records remote evidence.
    pub fn replace_at(&mut self, rows: Vec<Row>, now: Instant, wall_now: SystemTime) {
        self.snapshot.replace(rows);
        self.observed_at = Some((now, wall_now));
    }

    pub fn observe_at<Error>(
        &mut self,
        result: Result<Vec<Row>, Error>,
        now: Instant,
        wall_now: SystemTime,
    ) -> Result<(), Error> {
        self.snapshot.observe(result).map(|()| {
            self.observed_at = Some((now, wall_now));
        })
    }

    pub fn mark_stale(&mut self) {
        self.snapshot.mark_stale();
    }

    pub fn presentation_rows_mut(&mut self) -> &mut Vec<Row> {
        self.snapshot.presentation_rows_mut()
    }

    /// A pending refresh leaves prior evidence usable until it expires.
    /// The wall clock also detects suspend; a backward jump cannot extend
    /// the observation beyond its monotonic lifetime.
    pub fn freshness_at(
        &self,
        now: Instant,
        wall_now: Option<SystemTime>,
        retention: Duration,
    ) -> SnapshotFreshness {
        if self.snapshot.is_current()
            && self.observed_at.is_some_and(|(at, wall_at)| {
                now.saturating_duration_since(at) < retention
                    && wall_now
                        .and_then(|wall| wall.duration_since(wall_at).ok())
                        .is_none_or(|age| age < retention)
            })
        {
            SnapshotFreshness::Fresh
        } else {
            SnapshotFreshness::Stale
        }
    }
}

impl<Row> Deref for ObservedCatalog<Row> {
    type Target = CatalogSnapshot<Row>;

    fn deref(&self) -> &Self::Target {
        &self.snapshot
    }
}

#[cfg(test)]
mod tests {
    use super::ObservedCatalog;

    #[test]
    fn pending_refresh_and_presentation_do_not_change_the_accepted_list_lifetime() {
        use remuda_core::session::identity::SnapshotFreshness::{Fresh, Stale};
        use std::time::{Duration, Instant, SystemTime};

        let start = Instant::now();
        let wall = SystemTime::now();
        let retention = Duration::from_secs(10);
        let mut catalog = ObservedCatalog::default();
        assert_eq!(catalog.freshness_at(start, Some(wall), retention), Stale);
        catalog.replace_at(vec!["first"], start, wall);

        let pending = Duration::from_secs(9);
        assert_eq!(
            catalog.freshness_at(start + pending, Some(wall + pending), retention),
            Fresh
        );
        catalog.presentation_rows_mut().push("screen-only");
        assert_eq!(
            catalog.freshness_at(start + retention, Some(wall), retention),
            Stale
        );
        assert_eq!(
            catalog.freshness_at(start, Some(wall + retention), retention),
            Stale
        );
        assert_eq!(catalog.rows(), ["first", "screen-only"]);

        assert_eq!(
            catalog.observe_at(Err("timeout"), start, wall),
            Err("timeout")
        );
        assert_eq!(catalog.freshness_at(start, Some(wall), retention), Stale);
        catalog
            .observe_at(Ok::<_, ()>(vec!["replacement"]), start, wall)
            .unwrap();
        assert_eq!(catalog.freshness_at(start, Some(wall), retention), Fresh);
        assert_eq!(catalog.rows(), ["replacement"]);
    }
}
