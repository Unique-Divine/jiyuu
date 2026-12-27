use super::*;
use crate::{
    settings::test_dir::TestDir, store_api as api, store_fixture::*,
    store_node_reads_ffi::cbm_node_free_fields, store_rows::Node,
};
use std::{fs, path::Path, sync::mpsc, time::Duration};
unsafe extern "C" {
    fn cbm_store_dump_to_file(s: Store, dest: Text) -> i32;
    fn cbm_store_find_node_by_qn_any(s: Store, qn: Text, out: *mut Node) -> i32;
}

fn project(s: &TestStore, p: &CStr, root: &CStr) {
    // SAFETY: Both strings live through upsert.
    assert_eq!(
        unsafe { cbm_store_upsert_project(s.0, p.as_ptr(), root.as_ptr()) },
        0
    );
}
fn wal(path: &Path) {
    assert!(fs::metadata(path.with_extension("db-wal")).unwrap().len() > 0);
}
fn seal(s: &TestStore) -> i32 {
    // SAFETY: s retains the writer through sealing.
    unsafe { cbm_store_seal_for_atomic_publish(s.0) }
}
fn readonly(path: &Path) -> Connection {
    Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
}
fn sealed(path: &Path, projects: &[&str]) {
    let db = readonly(path);
    let mode: String = db
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "delete");
    match fs::metadata(path.with_extension("db-wal")) {
        Ok(file) => assert_eq!(file.len(), 0),
        Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::NotFound),
    }
    for p in projects {
        let n: i32 = db
            .query_row("SELECT count(*) FROM projects WHERE name=?1", [p], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(n, 1);
    }
}

#[test]
fn checkpoint_does_not_truncate_wal() {
    let dir = TestDir::new("checkpoint");
    let path = dir.path().join("test.db");
    let s = TestStore::open(&path);
    s.sql(|db|{
        db.execute_batch("INSERT OR IGNORE INTO projects(name,indexed_at,root_path) VALUES('p','2026-01-01','/tmp/p')").unwrap();
        for i in 0..100{
            db.execute("INSERT INTO nodes(project,label,name,qualified_name,file_path) VALUES('p','Function','fn',?1,'f.c')",[format!("p.module.fn_{i}")]).unwrap();
        }
    });
    wal(&path);
    // SAFETY: s owns the handle through checkpoint.
    assert_eq!(unsafe { api::checkpoint(s.0) }, 0);
    wal(&path);
}

#[test]
fn seal_for_atomic_publish_makes_main_file_self_contained() {
    let dir = TestDir::new("seal");
    let path = dir.path().join("test.db");
    let s = TestStore::open(&path);
    project(&s, c"sealed", c"/tmp/sealed");
    wal(&path);
    assert_eq!(seal(&s), 0);
    sealed(&path, &["sealed"]);
}

#[test]
fn seal_for_atomic_publish_fails_closed_while_reader_pins_wal() {
    let dir = TestDir::new("pin");
    let path = dir.path().join("test.db");
    let s = TestStore::open(&path);
    project(&s, c"reader_snapshot", c"/tmp/reader");
    let reader = readonly(&path);
    reader.execute_batch("BEGIN").unwrap();
    {
        let mut pin = reader.prepare("SELECT name FROM projects").unwrap();
        let mut rows = pin.query([]).unwrap();
        assert!(rows.next().unwrap().is_some());
        project(&s, c"after_snapshot", c"/tmp/after");
        s.sql(|db| db.execute_batch("PRAGMA busy_timeout=0").unwrap());
        wal(&path);
        assert_eq!(seal(&s), -1);
    }
    reader.execute_batch("COMMIT").unwrap();
    drop(reader);
    assert_eq!(seal(&s), 0);
    sealed(&path, &["reader_snapshot", "after_snapshot"]);
}

fn lock_check(
    p: &CStr,
    root: &CStr,
    qn: &CStr,
    read: impl FnOnce(&TestStore, i64),
) {
    let dir = TestDir::new("lock");
    let path = dir.path().join("test.db");
    let s = TestStore::open(&path);
    project(&s, p, root);
    let row = Node {
        project: p.as_ptr(),
        label: c"Function".as_ptr(),
        name: c"target".as_ptr(),
        qualified_name: qn.as_ptr(),
        file_path: c"target.c".as_ptr(),
        start_line: 1,
        end_line: 1,
        ..Default::default()
    };
    // SAFETY: The node borrows the keys through the call.
    let id = unsafe { cbm_store_upsert_node(s.0, &row) };
    assert!(id > 0);
    assert_eq!(seal(&s), 0);
    drop(s);
    let reader = TestStore::query(&path);
    read(&reader, id);
    drop(TestStore::open(&path));
    drop(reader);
}
#[test]
fn cached_count_queries_release_delete_mode_reader_lock() {
    let p = c"count_lock";
    // SAFETY: The reader remains live and the project is static.
    lock_check(p, c"/tmp/count_lock", c"count_lock.target", |s, _| unsafe {
        assert_eq!(api::count_nodes(s.0, p.as_ptr()), 1);
        assert_eq!(api::count_edges(s.0, p.as_ptr()), 0);
    });
}
#[test]
fn cached_node_lookups_release_delete_mode_reader_lock() {
    let p = c"lookup_lock";
    let qn = c"lookup_lock.target";
    // SAFETY: Free each returned node before reusing the output slot.
    lock_check(p, c"/tmp/lookup_lock", qn, |s, id| unsafe {
        let mut row = Node::default();
        assert_eq!(api::find_node_by_id(s.0, id, &mut row), 0);
        cbm_node_free_fields(&mut row);
        assert_eq!(
            api::find_node_by_qn(s.0, p.as_ptr(), qn.as_ptr(), &mut row),
            0
        );
        cbm_node_free_fields(&mut row);
        assert_eq!(cbm_store_find_node_by_qn_any(s.0, qn.as_ptr(), &mut row), 0);
        cbm_node_free_fields(&mut row);
    });
}
#[test]
fn dump_install_ignores_stale_wal_sidecar() {
    let dir = TestDir::new("stale");
    let path = dir.path().join("gen.db");
    let sidecar = dir.path().join("gen.db-wal");
    let p = c"walgen";
    let put = |s: &TestStore, name: &CStr, qn: &CStr| {
        project(s, p, c"/tmp/walgen");
        let n = Node {
            project: p.as_ptr(),
            label: c"Function".as_ptr(),
            name: name.as_ptr(),
            qualified_name: qn.as_ptr(),
            file_path: c"mod.py".as_ptr(),
            start_line: 1,
            end_line: 2,
            ..Default::default()
        };
        // SAFETY: The caller retains the strings through upsert.
        assert!(unsafe { cbm_store_upsert_node(s.0, &n) } > 0);
    };
    let stale = TestStore::open(&path);
    put(&stale, c"stale_gen_node", c"walgen.mod.stale_gen_node");
    wal(&path);
    let bytes = fs::read(&sidecar).unwrap();
    drop(stale);
    fs::write(&sidecar, bytes).unwrap();
    let fresh = TestStore::memory();
    put(&fresh, c"fresh_gen_node", c"walgen.mod.fresh_gen_node");
    let dest = CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: The path is live through installation.
    assert_eq!(unsafe { cbm_store_dump_to_file(fresh.0, dest.as_ptr()) }, 0);
    drop(fresh);
    let s = TestStore::open(&path);
    let count = |name: &CStr| {
        let mut rows = null_mut();
        let mut n = 0;
        // SAFETY: The caller retains the key and we release each result once.
        unsafe {
            assert_eq!(
                api::find_nodes_by_name(
                    s.0,
                    p.as_ptr(),
                    name.as_ptr(),
                    &mut rows,
                    &mut n
                ),
                0
            );
            api::free_nodes(rows, n);
        }
        n
    };
    assert!(count(c"fresh_gen_node") >= 1);
    assert_eq!(count(c"stale_gen_node"), 0);
}

#[test]
fn store_query_first_access_is_one_process_section() {
    crate::store_fixture::isolated_store_test(|| {
        use std::thread;
        unsafe extern "C" fn hold(ctx: Store) {
            // SAFETY: The sender outlives the opener thread.
            let tx = unsafe { &*ctx.cast::<mpsc::Sender<mpsc::Sender<()>>>() };
            let (release, wait) = mpsc::channel();
            if tx.send(release).is_ok() {
                let _ = wait.recv_timeout(Duration::from_secs(15));
            }
        }
        let dir = TestDir::new("first-access");
        let path = dir.path().join("g.db");
        drop(TestStore::open(&path));
        let (tx, rx) = mpsc::channel::<mpsc::Sender<()>>();
        seam::cbm_store_query_first_access_hook_for_testing(
            Some(hold),
            ptr::from_ref(&tx).cast_mut().cast(),
        );
        let opener = thread::spawn(move || drop(TestStore::query(&path)));
        let inside = rx.recv_timeout(Duration::from_secs(10));
        // SAFETY: Release the static mutex only if this thread acquired it.
        let rc = unsafe {
            let section = sqlite3_mutex_alloc(SQLITE_MUTEX_STATIC_APP1);
            let rc = sqlite3_mutex_try(section);
            if rc == SQLITE_OK {
                sqlite3_mutex_leave(section);
            }
            rc
        };
        if let Ok(release) = &inside {
            let _ = release.send(());
        }
        let result = opener.join();
        seam::cbm_store_query_first_access_hook_for_testing(None, null_mut());
        result.unwrap();
        inside.unwrap();
        assert_eq!(rc, SQLITE_BUSY);
    });
}
