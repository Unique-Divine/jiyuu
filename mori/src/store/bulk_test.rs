use super::*;
use crate::{
    settings::test_dir::TestDir,
    store_api as api,
    store_coverage_ffi::{Meta, Row},
    store_fixture::*,
};
use std::ffi::c_void;

unsafe extern "C" {
    fn cbm_store_upsert_file_hash(
        s: Store,
        p: Text,
        path: Text,
        hash: Text,
        mtime: i64,
        size: i64,
    ) -> i32;
    fn cbm_store_delete_file_hash(s: Store, p: Text, path: Text) -> i32;
    fn cbm_store_delete_project(s: Store, p: Text) -> i32;
    fn cbm_store_coverage_replace_ex(
        s: Store,
        p: Text,
        rows: *const Row,
        n: i32,
        meta: *const Meta,
    ) -> i32;
    fn cbm_store_coverage_replace(
        s: Store,
        p: Text,
        rows: *const Row,
        n: i32,
    ) -> i32;
}

fn assert_wal(path: &std::path::Path) {
    let db = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let mode: String = db
        .pragma_query_value(None, "journal_mode", |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
}

#[test]
fn bulk_pragma_wal_invariant() {
    let dir = TestDir::new("bulk");
    let path = dir.path().join("db");
    let s = TestStore::open(&path);
    assert_wal(&path);
    // SAFETY: The writer stays open throughout bulk mode.
    unsafe {
        assert_eq!(cbm_store_begin_bulk(s.0), 0);
        assert_wal(&path);
        assert_eq!(cbm_store_end_bulk(s.0), 0);
    }
}

#[test]
fn bulk_pragma_end_wal_invariant() {
    let dir = TestDir::new("bulk-end");
    let path = dir.path().join("db");
    let s = TestStore::open(&path);
    // SAFETY: The writer stays open throughout bulk mode.
    unsafe {
        assert_eq!(cbm_store_begin_bulk(s.0), 0);
        assert_eq!(cbm_store_end_bulk(s.0), 0);
    }
    assert_wal(&path);
}

#[cfg(unix)]
#[test]
fn bulk_crash_recovery() {
    const CHILD: &str = "MORI_BULK_CRASH_DB";
    if let Some(path) = std::env::var_os(CHILD) {
        let s = TestStore::open(std::path::Path::new(&path));
        // SAFETY: Leave the transaction open and exit without destructors.
        unsafe {
            assert_eq!(cbm_store_begin_bulk(s.0), 0);
            assert_eq!(cbm_store_begin(s.0), 0);
            assert_eq!(
                cbm_store_upsert_project(
                    s.0,
                    c"crashed".as_ptr(),
                    c"/tmp/crashed".as_ptr()
                ),
                0
            );
            libc::_exit(17);
        }
    }
    let dir = TestDir::new("bulk-crash");
    let path = dir.path().join("db");
    let s = TestStore::open(&path);
    // SAFETY: Strings are static and s owns the connection.
    assert_eq!(
        unsafe {
            cbm_store_upsert_project(
                s.0,
                c"baseline".as_ptr(),
                c"/tmp/baseline".as_ptr(),
            )
        },
        0
    );
    drop(s);
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .env(CHILD, &path)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(17));
    let s = TestStore::open(&path);
    let mut row = Default::default();
    // SAFETY: The only returned project is freed before reuse.
    unsafe {
        assert_eq!(api::get_project(s.0, c"baseline".as_ptr(), &mut row), 0);
        assert!(!row.name.is_null());
        assert_eq!(CStr::from_ptr(row.name), c"baseline");
        api::project_free_fields(&mut row);
        assert_eq!(api::get_project(s.0, c"crashed".as_ptr(), &mut row), -2);
    }
}

#[test]
fn coverage_meta_has_independent_unresolved_completeness() {
    TestStore::memory().sql(|db| {
        db.prepare("SELECT unresolved_calls_complete FROM index_coverage_meta")
            .unwrap();
    });
}

#[test]
fn coverage_meta_legacy_reader_preserves_general_metadata() {
    let dir = TestDir::new("legacy");
    let path = dir.path().join("db");
    let writer = TestStore::open(&path);
    let p = c"legacy-coverage".as_ptr();
    // SAFETY: Both keys are static and the store is open.
    assert_eq!(
        unsafe {
            cbm_store_upsert_project(
                writer.0,
                p,
                c"/tmp/legacy-coverage".as_ptr(),
            )
        },
        0
    );
    writer.sql(|db|db.execute_batch("DROP TABLE index_coverage_meta;
        CREATE TABLE index_coverage_meta(project TEXT PRIMARY KEY,generation TEXT,
        index_mode TEXT,recorded_at TEXT,recording_status TEXT,
        ignored_files_stored INTEGER,ignored_files_total INTEGER,
        coverage_version INTEGER,hash_records_complete INTEGER);
        INSERT INTO index_coverage_meta VALUES('legacy-coverage','generation','full',
        'recorded','truncated',1,2,5,1);").unwrap());
    drop(writer);
    for query in [true, false] {
        let s = if query {
            TestStore::query(&path)
        } else {
            TestStore::open(&path)
        };
        if !query {
            let value: i32 = s.sql(|db| {
                db.query_row(
                    "SELECT unresolved_calls_complete FROM index_coverage_meta",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
            });
            assert_eq!(value, 0);
        }
        let mut meta = Meta::default();
        // SAFETY: Read the returned fields before releasing the record.
        unsafe {
            assert_eq!(api::coverage_meta_get(s.0, p, &mut meta), 0);
            assert!(!meta.fields[4].is_null());
            assert_eq!(CStr::from_ptr(meta.fields[4]), c"truncated");
            assert_eq!((meta.stored, meta.total, meta.version), (1, 2, 5));
            assert!(meta.hashes);
            assert!(!meta.unresolved);
            api::coverage_meta_clear(&mut meta);
        }
    }
}

#[test]
fn coverage_meta_completeness_round_trip_and_failed_replace() {
    let s = TestStore::memory();
    let p = c"capture-meta".as_ptr();
    let row = Row {
        fields: [
            c"gap.js".as_ptr(),
            c"parse_partial".as_ptr(),
            c"2-3".as_ptr(),
        ],
    };
    let mut meta = Meta {
        fields: [
            null(),
            c"baseline".as_ptr(),
            c"full".as_ptr(),
            null(),
            c"complete".as_ptr(),
        ],
        version: 5,
        hashes: true,
        unresolved: true,
        ..Default::default()
    };
    let mut fetched = Meta::default();
    // SAFETY: Input fields are static. Release every returned record after inspection.
    unsafe {
        assert_eq!(
            cbm_store_upsert_project(s.0, p, c"/tmp/capture-meta".as_ptr()),
            0
        );
        assert_eq!(
            cbm_store_upsert_file_hash(
                s.0,
                p,
                row.fields[0],
                c"fixture".as_ptr(),
                0,
                0
            ),
            0
        );
        assert_eq!(cbm_store_coverage_replace_ex(s.0, p, &row, 1, &meta), 0);
        assert_eq!(api::coverage_meta_get(s.0, p, &mut fetched), 0);
        assert!(fetched.unresolved);
        api::coverage_meta_clear(&mut fetched);
        s.sql(|db|db.execute_batch("CREATE TRIGGER reject_capture_meta BEFORE UPDATE ON index_coverage_meta BEGIN SELECT RAISE(ABORT,'metadata fault'); END;").unwrap());
        meta.fields[1] = c"failed".as_ptr();
        meta.unresolved = false;
        assert_eq!(cbm_store_coverage_replace_ex(s.0, p, null(), 0, &meta), -1);
        assert_eq!(api::coverage_meta_get(s.0, p, &mut fetched), 0);
        assert!(!fetched.fields[1].is_null());
        assert_eq!(CStr::from_ptr(fetched.fields[1]), c"baseline");
        assert!(fetched.unresolved);
        api::coverage_meta_clear(&mut fetched);
        let mut rows = null_mut();
        let mut count = 0;
        assert_eq!(api::coverage_get(s.0, p, &mut rows, &mut count), 0);
        assert_eq!(count, 1);
        assert!(!rows.is_null() && !(*rows).fields[1].is_null());
        assert_eq!(CStr::from_ptr((*rows).fields[1]), c"parse_partial");
        api::free_coverage(rows, count);
        s.sql(|db| {
            db.execute_batch("DROP TRIGGER reject_capture_meta")
                .unwrap()
        });
        assert_eq!(cbm_store_coverage_replace_ex(s.0, p, &row, 1, &meta), 0);
        assert_eq!(api::coverage_meta_get(s.0, p, &mut fetched), 0);
        assert!(!fetched.unresolved);
        assert!(!fetched.fields[4].is_null());
        assert_eq!(CStr::from_ptr(fetched.fields[4]), c"complete");
        api::coverage_meta_clear(&mut fetched);
        assert_eq!(cbm_store_coverage_replace_ex(s.0, p, &row, 1, null()), 0);
        assert_eq!(api::coverage_meta_get(s.0, p, &mut fetched), -2);
    }
}

#[derive(Default)]
struct Cost {
    statements: i32,
    scans: i32,
    steps: i32,
}

unsafe extern "C" fn record(
    kind: u32,
    context: *mut c_void,
    statement: *mut c_void,
    _elapsed: *mut c_void,
) -> i32 {
    // SAFETY: PROFILE supplies a live statement and the test retains the counter until detach.
    unsafe {
        if kind != SQLITE_TRACE_PROFILE {
            return 0;
        }
        let stmt = statement.cast();
        let sql = sqlite3_sql(stmt);
        if sql.is_null() {
            return 0;
        }
        let text = CStr::from_ptr(sql).to_string_lossy();
        if text.contains("FROM index_unresolved_candidates")
            || text.contains("AND kind = 'unresolved_calls'")
        {
            let cost = &mut *context.cast::<Cost>();
            cost.statements += 1;
            cost.scans +=
                sqlite3_stmt_status(stmt, SQLITE_STMTSTATUS_FULLSCAN_STEP, 0);
            cost.steps +=
                sqlite3_stmt_status(stmt, SQLITE_STMTSTATUS_VM_STEP, 0);
        }
    }
    0
}

#[test]
fn unresolved_coverage_queries_use_file_and_candidate_indexes() {
    let mut cost = Cost::default();
    let s = TestStore::memory();
    let p = c"bounded-lookups".as_ptr();
    // SAFETY: The fixture owns the store and the keys are static.
    assert_eq!(
        unsafe {
            cbm_store_upsert_project(s.0, p, c"/tmp/bounded-lookups".as_ptr())
        },
        0
    );
    s.sql(|db|{
        let tx=db.unchecked_transaction().unwrap();
        for i in 0..=2000 {
            let path=format!("file-{i:04}.js");
            let candidate=if i==0{"target.fn"}else{"other.fn"};
            let detail=format!(r#"[{{"candidate":"{candidate}"}}]"#);
            tx.execute("INSERT INTO index_coverage(project,rel_path,kind,detail) VALUES('bounded-lookups',?1,'unresolved_calls',?2)",[&path,&detail]).unwrap();
            tx.execute("INSERT INTO index_unresolved_candidates(project,candidate,rel_path) VALUES('bounded-lookups',?1,?2)",[candidate,&path]).unwrap();
        }
        tx.commit().unwrap();
    });
    let mut rows = null_mut();
    let mut count = 0;
    // SAFETY: The callback borrows cost synchronously. The store drops before cost on unwind.
    unsafe {
        let db = cbm_store_get_db(s.0);
        assert_eq!(
            sqlite3_trace_v2(
                db,
                SQLITE_TRACE_PROFILE,
                Some(record),
                ptr::from_mut(&mut cost).cast()
            ),
            SQLITE_OK
        );
        assert_eq!(
            api::coverage_get_unresolved_path(
                s.0,
                p,
                c"file-0000.js".as_ptr(),
                &mut rows,
                &mut count
            ),
            0
        );
        assert_eq!(count, 1);
        assert!(!rows.is_null() && !(*rows).fields[0].is_null());
        assert_eq!(CStr::from_ptr((*rows).fields[0]), c"file-0000.js");
        api::free_coverage(rows, count);
        let mut found = false;
        assert_eq!(
            api::coverage_has_unresolved_candidate(
                s.0,
                p,
                c"target.fn".as_ptr(),
                &mut found
            ),
            0
        );
        assert!(found);
        assert_eq!(
            api::coverage_has_unresolved_candidate(
                s.0,
                p,
                c"absent.fn".as_ptr(),
                &mut found
            ),
            0
        );
        assert!(!found);
        assert_eq!(sqlite3_trace_v2(db, 0, None, null_mut()), SQLITE_OK);
    }
    assert_eq!(cost.statements, 3);
    assert_eq!(cost.scans, 0);
    assert!(cost.steps < 300);
}

#[test]
fn unresolved_candidate_index_tracks_replacement_pruning_and_markers() {
    let s = TestStore::memory();
    let p = c"candidate-lifecycle".as_ptr();
    let file = c"calls.js".as_ptr();
    let replace = |detail: &CStr| {
        let row = Row {
            fields: [file, c"unresolved_calls".as_ptr(), detail.as_ptr()],
        };
        // SAFETY: All row fields remain live through replacement.
        assert_eq!(unsafe { cbm_store_coverage_replace(s.0, p, &row, 1) }, 0);
    };
    let has = |candidate: &CStr| {
        let mut found = false;
        // SAFETY: The key is borrowed through the call and found is writable.
        assert_eq!(
            unsafe {
                api::coverage_has_unresolved_candidate(
                    s.0,
                    p,
                    candidate.as_ptr(),
                    &mut found,
                )
            },
            0
        );
        found
    };
    // SAFETY: Project and file keys are static and the store remains open.
    unsafe {
        assert_eq!(
            cbm_store_upsert_project(
                s.0,
                p,
                c"/tmp/candidate-lifecycle".as_ptr()
            ),
            0
        );
        assert_eq!(
            cbm_store_upsert_file_hash(s.0, p, file, c"fixture".as_ptr(), 0, 0),
            0
        );
        replace(cr#"[{"candidate":"old.fn"}]"#);
        assert!(has(c"old.fn"));
        replace(cr#"[{"candidate":"new.fn"}]"#);
        assert!(!has(c"old.fn"));
        assert!(has(c"new.fn"));
        for marker in
            [cr#"[{"truncated":true}]"#, c"invalid-json", c"{}", c"[1]"]
        {
            replace(marker);
            assert!(has(c"absent.fn"));
        }
        assert_eq!(cbm_store_delete_file_hash(s.0, p, file), 0);
        replace(c"[1]");
        assert!(!has(c"absent.fn"));
        assert_eq!(
            cbm_store_upsert_file_hash(s.0, p, file, c"fixture".as_ptr(), 0, 0),
            0
        );
        replace(c"[1]");
        assert_eq!(cbm_store_delete_project(s.0, p), 0);
        assert!(!has(c"absent.fn"));
    }
}
