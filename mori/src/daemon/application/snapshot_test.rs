use super::*;
use crate::daemon_application::native::{Store, StoreScope};
use admission_test::{
    cbm_log_set_format, cbm_log_set_level, cbm_log_set_sink_ex,
};
use watch_test::{cbm_store_open_path, cbm_watcher_index_failure_count};

unsafe extern "C" {
    fn cbm_store_open_path_query(path: *const c_char) -> Handle;
    fn cbm_store_meta_put(
        store: Handle,
        key: *const c_char,
        value: *const c_char,
    ) -> c_int;
    fn cbm_store_generation_advance(store: Handle) -> c_int;
    fn cbm_store_upsert_file_hash(
        store: Handle,
        project: *const c_char,
        path: *const c_char,
        hash: *const c_char,
        mtime: i64,
        size: i64,
    ) -> c_int;
    fn cbm_cross_repo_open_graph_snapshot(
        store: *mut Store,
        scope: *mut *mut StoreScope,
    ) -> bool;
    fn cbm_cross_repo_read_reverse_pending(
        store: *mut Store,
        project: *const c_char,
        pending: *mut bool,
    ) -> bool;
    fn cbm_store_read_scope_close(scope: *mut StoreScope) -> c_int;
    fn sqlite3_mutex_alloc(kind: c_int) -> Handle;
    fn sqlite3_mutex_enter(mutex: Handle);
    fn sqlite3_mutex_leave(mutex: Handle);
}

struct Db(Handle);
impl Drop for Db {
    fn drop(&mut self) {
        // SAFETY: each handle was opened once and belongs to this guard.
        unsafe {
            cbm_store_close(self.0);
        }
    }
}
impl Db {
    fn open(path: &std::path::Path, query: bool) -> Self {
        let path = path_text(path);
        // SAFETY: both functions borrow a terminated path and return an owned store.
        let db = unsafe {
            if query {
                cbm_store_open_path_query(path.as_ptr())
            } else {
                cbm_store_open_path(path.as_ptr())
            }
        };
        assert!(!db.is_null());
        Self(db)
    }
    fn cleared(&self, project: &CStr) -> bool {
        let mut scope = ptr::null_mut();
        let mut pending = true;
        // SAFETY: the observer outlives each fresh read scope and both outputs.
        unsafe {
            let read =
                cbm_cross_repo_open_graph_snapshot(self.0.cast(), &mut scope)
                    && !scope.is_null()
                    && cbm_cross_repo_read_reverse_pending(
                        self.0.cast(),
                        project.as_ptr(),
                        &mut pending,
                    );
            cbm_store_read_scope_close(scope) == 0 && read && !pending
        }
    }
}

static STARTED: AtomicBool = AtomicBool::new(false);
static PUBLISH: AtomicBool = AtomicBool::new(false);
static PROCEED: AtomicBool = AtomicBool::new(false);
static DEFERRED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn probe(line: *const c_char) {
    // SAFETY: the logger lends a terminated line to the sink.
    let Some(line) = (unsafe { borrow(line) }) else {
        return;
    };
    let text = line.to_string_lossy();
    if text.contains("cross_repo.recovery_scan_complete") {
        STARTED.store(true, Ordering::Release);
    } else if text.contains("daemon.index.result") {
        PUBLISH.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_millis(TIMEOUT.into());
        while !PROCEED.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::yield_now();
        }
    } else if text.contains("cross_repo.repair_deferred")
        && text.contains("reason=own_snapshot")
    {
        DEFERRED.store(true, Ordering::Release);
    }
}

struct FirstAccess(Handle);
impl Drop for FirstAccess {
    fn drop(&mut self) {
        // SAFETY: the test thread entered this static mutex and still owns it.
        unsafe {
            sqlite3_mutex_leave(self.0);
        }
    }
}

fn reverse(advance: bool) {
    run_isolated(Some(("MORI_PROVIDER_REPAIR", "1")), |_| {
        race(4201, Some(false), |r, s| {
            let name = r.name.to_str().unwrap();
            watch_test::seed_project(r.cache, r.root, name);
            // SAFETY: only this isolated process uses the sink and the static flags.
            unsafe {
                cbm_log_set_level(1);
                cbm_log_set_format(0);
                cbm_log_set_sink_ex(Some(probe), 0);
            }
            r.permanent();
            wait(|| STARTED.load(Ordering::Acquire));
            let request = tool(format!(
                r#"{{"repo_path":"{}","name":"{name}"}}"#,
                r.root.to_str().unwrap()
            ));
            let w = r.workers;
            w.hold_destroy.store(true, Ordering::Release);
            w.complete.store(true, Ordering::Release);
            thread::scope(|scope| {
                let _release = Release(w);
                let job = spawn(scope, &s, 1, &request);
                wait(|| w.destroys.load(Ordering::Acquire) == 1);
                {
                    let db = Db::open(r.db, false);
                    for (prefix, value) in [
                        ("cross_repo_peers", c"{}"),
                        ("cross_repo_reverse_pending", c"1"),
                    ] {
                        let key =
                            CString::new(format!("{prefix}:{name}")).unwrap();
                        // SAFETY: the writer and both strings live through this metadata write.
                        assert_eq!(
                            unsafe {
                                cbm_store_meta_put(
                                    db.0,
                                    key.as_ptr(),
                                    value.as_ptr(),
                                )
                            },
                            0
                        );
                    }
                    if advance {
                        // SAFETY: the writable store remains live.
                        assert_eq!(
                            unsafe { cbm_store_generation_advance(db.0) },
                            0
                        );
                    }
                }
                // Reopening on every poll would compete with recovery for first access.
                let observer = Db::open(r.db, true);
                w.hold_destroy.store(false, Ordering::Release);
                wait(|| PUBLISH.load(Ordering::Acquire));
                {
                    // SAFETY: SQLITE_MUTEX_STATIC_APP1 is SQLite's static first-access mutex.
                    let lock = unsafe { sqlite3_mutex_alloc(8) };
                    assert!(!lock.is_null());
                    // SAFETY: the guard releases the mutex on this thread, including on panic.
                    unsafe {
                        sqlite3_mutex_enter(lock);
                    }
                    let _guard = FirstAccess(lock);
                    PROCEED.store(true, Ordering::Release);
                    wait(|| {
                        DEFERRED.load(Ordering::Acquire) && job.is_finished()
                    });
                }
                indexed(job.join().unwrap());
                wait(|| observer.cleared(&r.name));
            });
        });
    });
}
#[test]
fn published() {
    reverse(true);
}
#[test]
fn unchanged() {
    reverse(false);
}

static RUNS: AtomicI32 = AtomicI32::new(0);
static RESULT: AtomicI32 = AtomicI32::new(0);
unsafe extern "C" fn record(
    _: *const c_char,
    _: *const c_char,
    _: Handle,
) -> c_int {
    RUNS.fetch_add(1, Ordering::Relaxed);
    RESULT.load(Ordering::Relaxed)
}

#[test]
fn moved_inputs() {
    race_with(4301, Some(true), record, |r, s| {
        r.workers.complete.store(true, Ordering::Release);
        let root = std::path::Path::new(r.root.to_str().unwrap());
        assert!(
            std::process::Command::new("git")
                .current_dir(root)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        let index = |digit: &str| {
            watch_test::seed_project(r.cache, r.root, r.name.to_str().unwrap());
            let db = Db::open(r.db, false);
            let hash = CString::new(digit.repeat(64)).unwrap();
            // SAFETY: the live writer copies each terminated string before returning.
            assert_eq!(
                unsafe {
                    cbm_store_upsert_file_hash(
                        db.0,
                        r.name.as_ptr(),
                        c"a.py".as_ptr(),
                        hash.as_ptr(),
                        1,
                        1,
                    )
                },
                0
            );
            drop(db);
            let reply = s.send(&index_frame(r.root), OK).unwrap();
            assert!(String::from_utf8(reply).unwrap().contains("indexed"));
        };
        let poll = || {
            RUNS.store(0, Ordering::Relaxed);
            for _ in 0..4 {
                r.watch.touch(&r.name);
            }
            RUNS.load(Ordering::Relaxed)
        };
        // SAFETY: the watcher and project name remain live until the test ends.
        let failures = || unsafe {
            cbm_watcher_index_failure_count(r.watch.watcher, r.name.as_ptr())
        };
        index("1");
        assert_eq!(poll(), 0);
        index("0"); // CBM_FILE_HASH_MOVED
        assert_eq!(poll(), 1);
        std::fs::write(root.join("late.py"), "x = 1\n").unwrap();
        RESULT.store(-1, Ordering::Relaxed);
        poll();
        RESULT.store(0, Ordering::Relaxed);
        assert!(failures() > 0);
        index("1");
        assert_eq!(failures(), 0);
    });
}
