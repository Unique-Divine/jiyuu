use super::*;
use crate::{
    settings::test_dir::TestDir,
    store_api as api,
    store_fixture::*,
    store_node_reads_ffi::cbm_node_free_fields,
    store_pattern_ffi::{Output, Params},
    store_rows::Node,
};
use std::{env, process::Command};

unsafe extern "C" {
    fn cbm_store_journal_size_limit(store: Store) -> i64;
}

// Set the variable before startup so cargo test's other threads never see it.
fn with_mmap(value: Option<&str>, check: impl FnOnce()) {
    const CHILD: &str = "MORI_MMAP_CHILD";
    if env::var_os(CHILD).is_some() {
        check();
        return;
    }
    let mut child = Command::new(env::current_exe().unwrap());
    child
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env_remove("CBM_SQLITE_MMAP_SIZE");
    if let Some(value) = value {
        child.env("CBM_SQLITE_MMAP_SIZE", value);
    }
    let output = child.output().unwrap();
    assert!(
        output.status.success()
            && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{output:?}"
    );
}

fn resolve(value: Option<&str>, expected: i64) {
    with_mmap(value, || {
        // SAFETY: The resolver reads the child's fixed environment.
        assert_eq!(unsafe { cbm_store_resolve_mmap_size() }, expected);
    });
}

#[test]
fn mmap_size_default_when_unset() {
    resolve(None, 67108864)
}
#[test]
fn mmap_size_zero_disables_mmap() {
    resolve(Some("0"), 0)
}
#[test]
fn mmap_size_explicit_value() {
    resolve(Some("1048576"), 1048576)
}
#[test]
fn mmap_size_negative_clamped_to_zero() {
    resolve(Some("-1"), 0)
}
#[test]
fn mmap_size_garbage_falls_back_to_default() {
    resolve(Some("not-a-number"), 67108864)
}
#[test]
fn mmap_size_partial_garbage_falls_back_to_default() {
    resolve(Some("123abc"), 67108864)
}

#[test]
fn store_open_with_mmap_disabled() {
    with_mmap(Some("0"), || {
        let dir = TestDir::new("mmap");
        let store = TestStore::open(&dir.path().join("db"));
        assert_eq!(pragma(&store, "mmap_size"), 0);
    });
}

#[test]
fn journal_size_limit_bounds_wal_issue1083() {
    let dir = TestDir::new("wal");
    let store = TestStore::open(&dir.path().join("db"));
    // SAFETY: Read on the connection that configured the limit.
    assert_eq!(unsafe { cbm_store_journal_size_limit(store.0) }, 268435456);
}

fn pragma(store: &TestStore, key: &str) -> i64 {
    store.sql(|db| db.pragma_query_value(None, key, |r| r.get(0)).unwrap())
}

fn mode(store: &TestStore) -> String {
    store.sql(|db| {
        db.pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap()
    })
}

#[test]
fn store_role_pragmas_issue1419() {
    let dir = TestDir::new("roles");
    let path = dir.path().join("db");
    let s = TestStore::open(&path);
    assert_eq!(mode(&s), "wal");
    assert_eq!(pragma(&s, "synchronous"), 1);
    assert_eq!(pragma(&s, "cache_size"), -65536);
    // SAFETY: The writer stays open through bulk mode and sealing.
    unsafe {
        assert_eq!(cbm_store_begin_bulk(s.0), 0);
        assert_eq!(pragma(&s, "synchronous"), 0);
        assert_eq!(cbm_store_end_bulk(s.0), 0);
        assert_eq!(pragma(&s, "synchronous"), 1);
        assert_eq!(pragma(&s, "cache_size"), -65536);
        assert_eq!(cbm_store_seal_for_atomic_publish(s.0), 0);
    }
    assert_eq!(pragma(&s, "synchronous"), 2);
    assert_eq!(mode(&s), "delete");
    drop(s);
    let q = TestStore::query(&path);
    assert!(q.sql(|db| db.is_readonly("main").unwrap()));
    assert_eq!(mode(&q), "delete");
    assert_eq!(pragma(&q, "cache_size"), -2000);
}

fn generation(s: &TestStore) -> Result<[c_char; 128], i32> {
    let mut buf = [0; 128];
    // SAFETY: buf has the stated capacity and the store is open.
    match unsafe { api::generation(s.0, buf.as_mut_ptr(), buf.len()) } {
        0 => Ok(buf),
        rc => Err(rc),
    }
}

#[test]
fn store_generation_tracks_mutations() {
    let a = TestStore::memory();
    let b = TestStore::memory();
    let upsert = |s: &TestStore| {
        // SAFETY: Inputs are static strings and s owns the handle.
        assert_eq!(
            unsafe {
                cbm_store_upsert_project(s.0, c"p".as_ptr(), c"/tmp/p".as_ptr())
            },
            0
        );
    };
    upsert(&a);
    let first = generation(&a).unwrap();
    assert_eq!(first[0], b'u' as c_char);
    assert_eq!(generation(&a).unwrap(), first);
    upsert(&a);
    assert_ne!(generation(&a).unwrap(), first);
    upsert(&b);
    assert_ne!(generation(&b).unwrap(), first);
}

#[test]
fn store_generation_rejects_malformed_metadata_atomically() {
    let s = TestStore::memory();
    let exec = |sql: &str| s.sql(|db| db.execute_batch(sql).unwrap());
    exec(
        "CREATE TABLE store_meta (k TEXT PRIMARY KEY, v TEXT);
          INSERT INTO store_meta VALUES('db_uid','0123456789abcdef');",
    );
    assert_eq!(generation(&s), Err(-1));
    let name = c"must-not-commit".as_ptr();
    // SAFETY: The project output is writable and all strings are static.
    unsafe {
        assert_eq!(
            cbm_store_upsert_project(
                s.0,
                name,
                c"/tmp/must-not-commit".as_ptr()
            ),
            -1
        );
        assert_eq!(api::get_project(s.0, name, &mut Default::default()), -2);
    }
    exec("INSERT INTO store_meta VALUES('mutation_gen','not-a-number');");
    assert_eq!(generation(&s), Err(-1));
    exec(
        "UPDATE store_meta SET v=CAST(X'31006a756e6b' AS TEXT) WHERE k='mutation_gen';",
    );
    assert_eq!(generation(&s), Err(-1));
}

#[test]
fn corrupt_page_scan_returns_error_not_truncation() {
    const N: i32 = 2000;
    let dir = TestDir::new("corrupt");
    let path = dir.path().join("c.db");
    let s = TestStore::open(&path);
    let project = c"corr".as_ptr();
    let label = c"Function".as_ptr();
    // SAFETY: All text fields stay live through their upserts.
    unsafe {
        assert_eq!(
            cbm_store_upsert_project(s.0, project, c"/tmp/corr".as_ptr()),
            0
        );
        for i in 0..N {
            let name = format!("corrupt_probe_fn_{i:04}");
            let qn=CString::new(format!("corr.some.rather.long.module.path.to.fill.table.pages.{name}_padding_padding")).unwrap();
            let name = CString::new(name).unwrap();
            let node = Node {
                project,
                label,
                name: name.as_ptr(),
                qualified_name: qn.as_ptr(),
                file_path: c"src/corrupt_probe.py".as_ptr(),
                start_line: i + 1,
                end_line: i + 2,
                ..Default::default()
            };
            assert!(cbm_store_upsert_node(s.0, &node) > 0);
        }
    }
    let search = |s: &TestStore, limit| {
        // SAFETY: Zero is valid for the other pointers, flags and numbers.
        let params = Params {
            project,
            label,
            limit,
            ..unsafe { std::mem::zeroed() }
        };
        let mut out = Output::default();
        // SAFETY: Params borrows static strings and we free the output once.
        unsafe {
            let rc = api::search(s.0, &params, &mut out);
            let total = out.total;
            api::search_free(&mut out);
            (rc, total)
        }
    };
    assert_eq!(search(&s, 50), (0, N));
    drop(s);

    // The band must cross node leaves. Even a complete successful scan fails below.
    let mut bytes = std::fs::read(&path).unwrap();
    let pages = bytes.len() / 4096;
    assert!(pages > 48);
    let start = pages / 4 * 4096;
    bytes[start..start + 40 * 4096].fill(0);
    std::fs::write(&path, bytes).unwrap();
    let s = TestStore::open(&path);
    assert_eq!(search(&s, N).0, -1);
    let mut hits = null_mut();
    let mut count = 0;
    // SAFETY: Outputs are writable and the result is released once.
    unsafe {
        let rc = api::find_nodes_by_qn_suffix(
            s.0,
            project,
            c"padding_padding".as_ptr(),
            &mut hits,
            &mut count,
        );
        api::free_nodes(hits, count);
        assert_eq!(rc, -1);
    }
}

#[test]
fn store_read_batch_snapshot_renews() {
    let dir = TestDir::new("batch");
    let path = dir.path().join("batch.db");
    let writer = TestStore::open(&path);
    let root = CString::new(dir.path().as_os_str().as_encoded_bytes()).unwrap();
    let project = c"p".as_ptr();
    let qualified_name = c"p.a".as_ptr();
    let rename = |name: &CStr| {
        let node = Node {
            project,
            qualified_name,
            label: c"Function".as_ptr(),
            name: name.as_ptr(),
            file_path: c"a.c".as_ptr(),
            ..Default::default()
        };
        // SAFETY: All borrowed fields outlive the call.
        assert!(unsafe { cbm_store_upsert_node(writer.0, &node) } > 0);
    };
    // SAFETY: The store and path remain live.
    assert_eq!(
        unsafe { cbm_store_upsert_project(writer.0, project, root.as_ptr()) },
        0
    );
    rename(c"before");
    let reader = TestStore::query(&path);
    let name = || {
        let mut node = Node::default();
        // SAFETY: Copy the returned name before freeing its owner.
        unsafe {
            assert_eq!(
                api::find_node_by_qn(
                    reader.0,
                    project,
                    qualified_name,
                    &mut node
                ),
                0
            );
            assert!(!node.name.is_null());
            let result = CStr::from_ptr(node.name).to_owned();
            cbm_node_free_fields(&mut node);
            result
        }
    };
    // SAFETY: Both handles stay open through all batch and transaction operations.
    unsafe {
        assert!(api::read_batch_begin(reader.0));
        assert!(!api::read_batch_begin(reader.0));
        assert_eq!(name().as_c_str(), c"before");
        rename(c"after");
        assert_eq!(name().as_c_str(), c"before");
        cbm_store_read_batch_expire_for_test(reader.0);
        assert_eq!(name().as_c_str(), c"after");
        api::read_batch_end(reader.0);
        rename(c"latest");
        assert_eq!(name().as_c_str(), c"latest");
        assert_eq!(cbm_store_begin(writer.0), 0);
        assert!(!api::read_batch_begin(writer.0));
        assert_eq!(cbm_store_rollback(writer.0), 0);
        assert!(api::read_batch_begin(reader.0));
    }
}
