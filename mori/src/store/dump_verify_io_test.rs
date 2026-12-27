use super::*;
use crate::{
    settings::test_dir::TestDir, store_api, store_fixture::*, store_rows::Node,
};
use std::path::Path;

unsafe extern "C" {
    fn cbm_dump_verify_is_degraded(
        committed: i32,
        persisted: i32,
        ratio: f64,
        floor: i32,
    ) -> bool;
}
const PROJECT: &CStr = c"io_dump_verify";
fn degraded(committed: i32, persisted: i32) -> bool {
    // SAFETY: Scalar inputs with the default ratio and minimum floor in dump_verify.h.
    unsafe { cbm_dump_verify_is_degraded(committed, persisted, 0.5, 50) }
}
fn write(path: &Path, count: i32) {
    let s = TestStore::open(path);
    // SAFETY: Project strings are static and the store owns the transaction.
    unsafe {
        assert_eq!(
            cbm_store_upsert_project(
                s.0,
                PROJECT.as_ptr(),
                c"/tmp/io_dump_verify".as_ptr()
            ),
            0
        );
        assert_eq!(cbm_store_begin(s.0), 0);
        insert(&s, 0..count);
        assert_eq!(cbm_store_commit(s.0), 0);
    }
}
fn insert(s: &TestStore, range: std::ops::Range<i32>) {
    for i in range {
        let qn = CString::new(format!("io.node.{i}")).unwrap();
        let node = Node {
            project: PROJECT.as_ptr(),
            label: c"Function".as_ptr(),
            name: c"n".as_ptr(),
            qualified_name: qn.as_ptr(),
            file_path: c"io.c".as_ptr(),
            start_line: i,
            end_line: i,
            ..Default::default()
        };
        // SAFETY: The qualified name lives through this upsert.
        assert!(unsafe { cbm_store_upsert_node(s.0, &node) } >= 0);
    }
}
fn persisted(path: &Path) -> i32 {
    let s = TestStore::query(path);
    // SAFETY: The query store and project name live through the count.
    unsafe { store_api::count_nodes(s.0, PROJECT.as_ptr()) }
}
#[test]
fn dump_verify_io_full_persist_ok() {
    let dir = TestDir::new("persist");
    let path = dir.path().join("index.db");
    write(&path, 200);
    let n = persisted(&path);
    assert_eq!(n, 200);
    assert!(!degraded(200, n));
}
#[test]
fn dump_verify_io_shortfall_after_delete() {
    let dir = TestDir::new("shortfall");
    let path = dir.path().join("index.db");
    write(&path, 1000);
    assert!(!degraded(1000, persisted(&path)));
    let s = TestStore::open(&path);
    // SAFETY: The store is open and the SQL is static.
    assert_eq!(
        unsafe {
            cbm_store_exec(
                s.0,
                c"DELETE FROM nodes WHERE start_line >= 100".as_ptr(),
            )
        },
        0
    );
    drop(s);
    let n = persisted(&path);
    assert_eq!(n, 100);
    assert!(degraded(1000, n));
}
#[cfg(unix)]
#[test]
fn dump_verify_io_fork_crash_uncommitted_discarded() {
    const CHILD: &str = "MORI_UNCOMMITTED_DUMP_DB";
    if let Some(path) = std::env::var_os(CHILD) {
        let s = TestStore::open(Path::new(&path));
        // SAFETY: The child owns this store until abrupt process exit.
        assert_eq!(unsafe { cbm_store_begin(s.0) }, 0);
        insert(&s, 1000..6000);
        // Skip SQLite cleanup and signal that the entire batch was written.
        std::process::exit(42);
    }
    let dir = TestDir::new("uncommitted");
    let path = dir.path().join("index.db");
    write(&path, 60);
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .env(CHILD, &path)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(42));
    let n = persisted(&path);
    assert_eq!(n, 60);
    assert!(degraded(5060, n));
}
