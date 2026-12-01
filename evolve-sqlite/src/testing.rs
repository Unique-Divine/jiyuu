//! Check a fresh database and saved migration prefixes against one schema.

use std::path::{Path, PathBuf};

use rusqlite::Connection;

use crate::{
    CheckError, DerivedSql, Error, RebuildPolicy, Spec, backup, schema::Schema,
};

/// The inputs for a disposable upgrade-path test.
pub struct UpgradePaths<'a> {
    /// The current migration spec for all paths in the test.
    pub spec: Spec<'a>,
    /// The expected final schema, loaded from the project's reference SQL.
    pub schema: &'a Schema,
    /// One saved database per earlier migration, in migration order.
    ///
    /// The first fixture must contain migration 01, the second migrations
    /// 01 and 02, and so on through the version just before the final one.
    /// The helper opens these fixtures as backup sources and migrates copies.
    pub snapshots: &'a [&'a Path],
    /// The same rebuild policy used in the project's migration plan.
    pub rebuilds: &'a RebuildPolicy,
    /// The project's current derived definitions. Use an empty slice if absent.
    pub derived: &'a [DerivedSql<'a>],
}

/// A failure in the fresh or historical path of the upgrade test.
#[derive(Debug, thiserror::Error)]
pub enum UpgradePathError {
    /// A snapshot is missing or extra.
    #[error("expected {expected} historical snapshots, got {actual}")]
    SnapshotCount { expected: usize, actual: usize },
    /// The fresh database failed to initialize or pass a check.
    #[error("fresh database: {0}")]
    Fresh(#[source] Error),
    /// The saved fixture could not be copied, migrated, or verified.
    #[error("historical snapshot {path}: {source}")]
    Snapshot {
        path: PathBuf,
        #[source]
        source: Error,
    },
}

impl UpgradePaths<'_> {
    /// Apply and verify the full sequence on an empty file and the missing
    /// suffix on each copied snapshot. All destinations are temporary files.
    ///
    /// The capture callback runs on each snapshot copy before migration. The
    /// verifier receives its baseline as `Some`, or `None` for the fresh
    /// path. Both callbacks run with the migration engine's read-only SQL
    /// permissions. The helper verifies the final schema before invoking the
    /// project verifier and validates the final ledger before cleanup.
    pub fn check<T>(
        &self,
        capture: impl Fn(&Connection) -> Result<T, CheckError>,
        verify: impl Fn(&Connection, Option<T>) -> Result<(), CheckError>,
    ) -> Result<(), UpgradePathError> {
        let expected = self.spec.migrations.len().saturating_sub(1);
        if self.snapshots.len() != expected {
            return Err(UpgradePathError::SnapshotCount {
                expected,
                actual: self.snapshots.len(),
            });
        }
        let dir = tempfile::tempdir()
            .map_err(|err| UpgradePathError::Fresh(err.into()))?;
        let fresh = dir.path().join("fresh.sqlite");
        std::fs::File::create(&fresh)
            .map_err(|err| UpgradePathError::Fresh(err.into()))?;
        self.check_path(&fresh, 0, |_| Ok(None), &verify)
            .map_err(UpgradePathError::Fresh)?;

        for (index, source) in self.snapshots.iter().enumerate() {
            let ordinal = index + 1;
            let copy = dir.path().join(format!("{ordinal:02}.sqlite"));
            let check = || {
                backup::create(source, &copy)?;
                self.check_path(
                    &copy,
                    ordinal,
                    |conn| capture(conn).map(Some),
                    &verify,
                )
            };
            check().map_err(|error| UpgradePathError::Snapshot {
                path: source.to_path_buf(),
                source: error,
            })?;
        }
        Ok(())
    }

    fn check_path<T>(
        &self,
        path: &Path,
        ordinal: usize,
        capture: impl FnOnce(&Connection) -> Result<Option<T>, CheckError>,
        verify: impl FnOnce(&Connection, Option<T>) -> Result<(), CheckError>,
    ) -> Result<(), Error> {
        let plan =
            self.spec
                .plan_with_derived(path, self.rebuilds, self.derived)?;
        if plan.applied() != ordinal {
            return Err(Error::Drift(format!(
                "expected fixture at migration {ordinal}, got {}",
                plan.applied()
            )));
        }
        self.spec.apply(&plan, capture, |conn, baseline| {
            self.schema.verify(conn)?;
            verify(conn, baseline)
        })?;

        let plan =
            self.spec
                .plan_with_derived(path, self.rebuilds, self.derived)?;
        if !plan.pending().is_empty() || plan.pending_derived().next().is_some()
        {
            return Err(Error::Drift("upgrade left pending changes".into()));
        }
        Ok(())
    }
}
