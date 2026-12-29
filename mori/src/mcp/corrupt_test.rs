use super::*;
use std::path::PathBuf;

unsafe extern "C" {
    fn cbm_store_prepare_for_publish(store: Handle) -> i32;
    pub(super) fn cbm_remove_db_sidecars(path: Text) -> i32;
    fn cbm_mcp_server_set_quarantine_test_hook(
        s: Handle,
        callback: Option<Begin>,
        context: Handle,
    );
}
fn db_path(dir: &Path, p: &str) -> PathBuf {
    dir.join(format!("{p}.db"))
}
fn corrupt(dir: &Path, p: &str) {
    drop(Db::seed(dir, p, Path::new("826")));
}
fn query(file: &Path) -> Db {
    // SAFETY: the query store copies the borrowed path and transfers ownership.
    let db = Db(unsafe { store_api::open_path_query(path(file).as_ptr()) });
    assert!(!db.0.is_null());
    db
}
fn root(db: &Db, project: &str) -> String {
    let mut out = crate::store_projects_ffi::Project::default();
    // SAFETY: copy the root before releasing all owned output fields.
    unsafe {
        assert_eq!(
            store_api::get_project(db.0, c(project).as_ptr(), &mut out),
            0
        );
        assert!(!out.root_path.is_null());
        let root = CStr::from_ptr(out.root_path).to_str().unwrap().to_owned();
        store_api::project_free_fields(&mut out);
        root
    }
}
fn backups(dir: &Path, p: &str) -> Vec<PathBuf> {
    let prefix = format!("{p}.db.corrupt");
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|file| {
            file.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with(&prefix)
        })
        .collect()
}
fn unique(dir: &Path, p: &str, count: usize) -> PathBuf {
    let files = backups(dir, p);
    assert_eq!(files.len(), count);
    let prefix = format!("{p}.db.corrupt.");
    files
        .into_iter()
        .find(|file| {
            file.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .strip_prefix(&prefix)
                .is_some_and(|s| {
                    s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())
                })
        })
        .unwrap()
}

#[test]
fn query_and_recovery() {
    isolated(|dir| {
        let p = "guard-corrupt-project";
        let file = db_path(dir, p);
        corrupt(dir, p);
        {
            let s = Server::new();
            s.guard(false);
            let reply =
                s.call("search_graph", json!({"project":p,"name_pattern":".*"}));
            assert!(reply.contains("corrupt"));
            s.events(&[], &[]);
        }
        assert!(file.exists());
        assert!(backups(dir, p).is_empty());
        corrupt(dir, p);
        {
            let s = Server::new();
            s.guard(true);
            s.probe().observe = Some(file.clone());
            mutation_test::read(&s, p);
            s.events(&[], &[p]);
            assert_eq!(s.probe().tries, [p]);
            assert_eq!(s.probe().present, [true, false]);
        }
        assert!(!file.exists());
        unique(dir, p, 1);
    });
}

fn wal(dir: &Path, p: &str, run: impl FnOnce(&Server)) {
    let file = db_path(dir, p);
    let wal = dir.join(format!("{p}.db-wal"));
    let writer = Db::open(&file);
    // SAFETY: this connection borrows the live writer for just the fixture setup.
    let db = unsafe {
        rusqlite::Connection::from_handle(store_api::get_db(writer.0))
    }
    .unwrap();
    db.execute_batch("PRAGMA wal_autocheckpoint=0;").unwrap();
    upsert(writer.0, p, Path::new("826"));
    db.execute_batch("CREATE TABLE IF NOT EXISTS guard_wal_sentinel(value TEXT); INSERT INTO guard_wal_sentinel(value) VALUES('committed');").unwrap();
    drop(db);
    let bytes = || [fs::read(&file).unwrap(), fs::read(&wal).unwrap()];
    let before = bytes();
    assert!(before.iter().all(|data| !data.is_empty()));
    let s = Server::new();
    s.guard(false);
    run(&s);
    assert!(bytes() == before, "live database or WAL changed");
}

#[test]
fn denied_wal() {
    isolated(|dir| {
        let p = "guard-corrupt-denied";
        wal(dir, p, |s| {
            s.probe().deny = 1;
            s.call("search_graph", json!({"project":p,"name_pattern":".*"}));
            s.events(&[], &[]);
            assert!(backups(dir, p).is_empty());
        });
    });
}

fn busy(p: &str, install: bool, reason: &str) {
    isolated(|dir| {
        corrupt(dir, p);
        let s = Server::new();
        s.guard(install);
        if install {
            s.probe().deny_try = 1;
        }
        error(&mutation_test::read(&s, p), reason);
        s.events(&[], &[]);
        assert_eq!(s.probe().tries.len(), usize::from(install));
        assert!(db_path(dir, p).exists() && backups(dir, p).is_empty());
    });
}
#[test]
fn retryable() {
    busy(
        "guard-adr-corrupt-busy",
        true,
        "project is busy; retry after indexing",
    );
}
#[test]
fn missing_try() {
    busy(
        "guard-adr-corrupt-config",
        false,
        "project recovery requires a nonblocking mutation guard",
    );
}

#[test]
fn recheck() {
    isolated(|dir| {
        let p = "guard-corrupt-recheck";
        let valid = "/tmp/guard-corrupt-replacement";
        let live = db_path(dir, p);
        corrupt(dir, p);
        let replacement = dir.join(format!("{p}.replacement.db"));
        let db = Db::open(&replacement);
        upsert(db.0, p, Path::new(valid));
        // SAFETY: the fixture exclusively owns this writer until publish preparation ends.
        assert_eq!(unsafe { cbm_store_prepare_for_publish(db.0) }, 0);
        drop(db);
        let s = Server::new();
        s.guard(false);
        s.probe().replacement = Some((replacement.clone(), live.clone()));
        success(&mutation_test::update(
            &s,
            p,
            "# ADR\n\nPending replacement.",
        ));
        s.events(&[p], &[p]);
        assert_eq!(s.probe().replaced, Some(true));
        drop(s);
        assert!(!replacement.exists() && live.exists());
        let check = query(&live);
        // SAFETY: the fixture retains its query handle throughout the check.
        assert!(unsafe { store_api::check_integrity(check.0) });
        assert_eq!(root(&check, p), valid);
        assert!(backups(dir, p).is_empty());
    });
}

#[test]
fn preserve_previous() {
    isolated(|dir| {
        let p = "guard-corrupt-unique";
        corrupt(dir, p);
        let existing = dir.join(format!("{p}.db.corrupt"));
        let bytes = b"previous-backup-must-survive\n";
        fs::write(&existing, bytes).unwrap();
        let s = Server::new();
        s.guard(false);
        mutation_test::update(&s, p, "# ADR\n\nPending quarantine.");
        s.events(&[p], &[p]);
        drop(s);
        assert_eq!(fs::read(existing).unwrap(), bytes);
        let backup = query(&unique(dir, p, 2));
        // SAFETY: the fixture retains the query handle throughout the check.
        assert!(!unsafe { store_api::check_integrity(backup.0) });
        assert!(!db_path(dir, p).exists());
    });
}

unsafe extern "C" fn step(ctx: Handle, name: Text) -> bool {
    // SAFETY: this server owns the probe and lends a terminated step name.
    let (mut p, name) = unsafe {
        (
            (&*ctx.cast::<Mutex<Probe>>()).lock().unwrap(),
            CStr::from_ptr(name).to_string_lossy().into_owned(),
        )
    };
    p.steps.push(name);
    p.steps.len() != p.fail_at
}

fn publication(p: &str, fail_at: usize) {
    isolated(|dir| {
        wal(dir, p, |s| {
            s.probe().fail_at = fail_at;
            // SAFETY: the server retains its boxed callback context through teardown.
            unsafe {
                cbm_mcp_server_set_quarantine_test_hook(
                    s.0,
                    Some(step),
                    std::ptr::from_ref(&*s.1).cast_mut().cast(),
                );
            }
            mutation_test::update(s, p, "# ADR\n\nPending publish.");
            s.events(&[p], &[p]);
            assert_eq!(
                s.probe().steps,
                &["before_snapshot_publish", "after_snapshot_publish"]
                    [..fail_at]
            );
            if fail_at == 1 {
                assert!(backups(dir, p).is_empty());
                return;
            }
            let backup = unique(dir, p, 1);
            assert_eq!(root(&query(&backup), p), "826");
            for suffix in ["-wal", "-shm"] {
                assert!(
                    !Path::new(&format!("{}{suffix}", backup.display()))
                        .exists()
                );
            }
        });
    });
}
#[test]
fn before_publish() {
    publication("guard-corrupt-publish-fail", 1);
}
#[test]
fn after_publish() {
    publication("guard-corrupt-after-publish", 2);
}
