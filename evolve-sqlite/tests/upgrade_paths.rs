use std::{cell::Cell, fs, path::Path};

use evolve_sqlite::{
    CheckError, DerivedSql, Error, Migration, RebuildPolicy, Spec,
    schema::Schema,
    testing::{UpgradePathError, UpgradePaths},
};
use rusqlite::Connection;
use tempfile::TempDir;

const SPEC: Spec<'_> = Spec {
    app_id: 0x5550_4752,
    migrations: &[
        Migration {
            name: "01_create_booking.sql",
            sql: "CREATE TABLE booking (id INTEGER PRIMARY KEY, status TEXT);
                  INSERT INTO booking VALUES (1, 'pending');",
        },
        Migration {
            name: "02_add_notes.sql",
            sql: "ALTER TABLE booking ADD COLUMN notes TEXT;",
        },
        Migration {
            name: "03_index_status.sql",
            sql: "CREATE INDEX booking_status ON booking(status);",
        },
    ],
};

const DERIVED: &[DerivedSql<'_>] = &[DerivedSql {
    name: "current_bookings",
    sql: "CREATE VIEW current_bookings AS SELECT id, status FROM booking;",
    fts_rebuilds: &[],
}];

const EXPECTED: &str =
    "CREATE TABLE booking (id INTEGER PRIMARY KEY, status TEXT, notes TEXT);
    CREATE INDEX booking_status ON booking(status);
    CREATE VIEW current_bookings AS SELECT id, status FROM booking;";

fn snapshot(
    path: &Path,
    ordinal: usize,
    status: &str,
) -> Result<(), CheckError> {
    fs::File::create(path)?;
    let spec = Spec {
        migrations: &SPEC.migrations[..ordinal],
        ..SPEC
    };
    spec.apply(&spec.plan(path)?, |_| Ok(()), |_, ()| Ok(()))?;
    Connection::open(path)?
        .execute("UPDATE booking SET status = ?1", [status])?;
    Ok(())
}

fn status(conn: &Connection) -> Result<String, CheckError> {
    Ok(
        conn.query_row("SELECT status FROM booking WHERE id = 1", [], |row| {
            row.get(0)
        })?,
    )
}

#[test]
fn checks_fresh_and_every_saved_prefix_without_mutating_fixtures()
-> Result<(), CheckError> {
    let dir = TempDir::new()?;
    let first = dir.path().join("first.sqlite");
    let second = dir.path().join("second.sqlite");
    snapshot(&first, 1, "confirmed")?;
    snapshot(&second, 2, "cancelled")?;
    let source_bytes = [fs::read(&first)?, fs::read(&second)?];
    let checked = Cell::new(0);

    UpgradePaths {
        spec: SPEC,
        schema: &Schema::from_sql(EXPECTED)?,
        snapshots: &[&first, &second],
        rebuilds: &RebuildPolicy::default(),
        derived: DERIVED,
    }
    .check(status, |conn, before| {
        let observed = status(conn)?;
        assert_eq!(
            [None, Some("confirmed"), Some("cancelled")][checked.get()],
            before.as_deref()
        );
        assert_eq!(observed, before.as_deref().unwrap_or("pending"));
        let view: String =
            conn.query_row("SELECT status FROM current_bookings", [], |row| {
                row.get(0)
            })?;
        assert_eq!(view, observed);
        checked.set(checked.get() + 1);
        Ok(())
    })?;

    assert_eq!(checked.get(), 3);
    assert_eq!([fs::read(first)?, fs::read(second)?], source_bytes);
    Ok(())
}

#[test]
fn rejects_missing_and_wrong_version_fixtures() -> Result<(), CheckError> {
    let dir = TempDir::new()?;
    let first = dir.path().join("first.sqlite");
    snapshot(&first, 1, "confirmed")?;
    let spec = UpgradePaths {
        spec: SPEC,
        schema: &Schema::from_sql(EXPECTED)?,
        snapshots: &[&first],
        rebuilds: &RebuildPolicy::default(),
        derived: DERIVED,
    };
    assert!(matches!(
        spec.check(status, |_, _| Ok(())),
        Err(UpgradePathError::SnapshotCount {
            expected: 2,
            actual: 1
        })
    ));
    let duplicate = UpgradePaths {
        snapshots: &[&first, &first],
        ..spec
    };
    let result = duplicate.check(status, |_, _| Ok(()));
    assert!(matches!(
        result,
        Err(UpgradePathError::Snapshot { path, source: Error::Drift(detail) })
            if path == first && detail == "expected fixture at migration 2, got 1"
    ));
    Ok(())
}

#[test]
fn rejects_wrong_identity_and_migration_checksums() -> Result<(), CheckError> {
    let dir = TempDir::new()?;
    let first = dir.path().join("first.sqlite");
    let second = dir.path().join("second.sqlite");
    snapshot(&first, 1, "confirmed")?;
    snapshot(&second, 2, "cancelled")?;
    let fixture = Connection::open(&first)?;
    let matrix = UpgradePaths {
        spec: SPEC,
        schema: &Schema::from_sql(EXPECTED)?,
        snapshots: &[&first, &second],
        rebuilds: &RebuildPolicy::default(),
        derived: DERIVED,
    };

    fixture.pragma_update(None, "application_id", 1)?;
    assert!(matches!(
        matrix.check(status, |_, _| Ok(())),
        Err(UpgradePathError::Snapshot { path, source: Error::WrongDatabase { .. } })
            if path == first
    ));

    fixture.pragma_update(None, "application_id", SPEC.app_id)?;
    fixture
        .execute("UPDATE evolve_sqlite_migration SET sha256 = 'invalid'", [])?;
    assert!(matches!(
        matrix.check(status, |_, _| Ok(())),
        Err(UpgradePathError::Snapshot { path, source: Error::Drift(_) })
            if path == first
    ));
    Ok(())
}

#[test]
fn rejects_schema_drift_and_adopter_verification_failures()
-> Result<(), CheckError> {
    let dir = TempDir::new()?;
    let first = dir.path().join("first.sqlite");
    let second = dir.path().join("second.sqlite");
    snapshot(&first, 1, "confirmed")?;
    snapshot(&second, 2, "cancelled")?;
    let matrix = UpgradePaths {
        spec: SPEC,
        schema: &Schema::from_sql(EXPECTED)?,
        snapshots: &[&first, &second],
        rebuilds: &RebuildPolicy::default(),
        derived: DERIVED,
    };

    let result = matrix.check(status, |_, before| {
        if before.is_some() {
            return Err(
                std::io::Error::other("adopter row invariant failed").into()
            );
        }
        Ok(())
    });
    assert!(matches!(
        result,
        Err(UpgradePathError::Snapshot { path, source: Error::Verification(error) })
            if path == first && error.to_string() == "adopter row invariant failed"
    ));

    Connection::open(&first)?
        .execute("CREATE TABLE unexpected (id INTEGER)", [])?;
    assert!(matches!(
        matrix.check(status, |_, _| Ok(())),
        Err(UpgradePathError::Snapshot { path, source: Error::Verification(_) })
            if path == first
    ));
    Ok(())
}
