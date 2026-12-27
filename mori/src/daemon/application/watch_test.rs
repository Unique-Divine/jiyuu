use super::*;
use std::{
    fs,
    path::{Path, PathBuf},
};

unsafe extern "C" {
    pub(super) fn cbm_store_open_path(path: *const c_char) -> Handle;
    fn cbm_store_upsert_project(
        store: Handle,
        name: *const c_char,
        root: *const c_char,
    ) -> c_int;
    fn cbm_watcher_touch(watcher: Handle, project: *const c_char);
    fn cbm_watcher_poll_once(watcher: Handle) -> c_int;
    pub(super) fn cbm_watcher_index_failure_count(
        watcher: Handle,
        project: *const c_char,
    ) -> c_int;
    fn cbm_watcher_set_poll_non_git(watcher: Handle, enabled: bool);
}

impl Session<'_> {
    pub(super) fn cancel(&self) {
        let cb = &self.app.callbacks;
        // SAFETY: this session remains open through the callback.
        unsafe {
            cb.session_cancel.unwrap()(cb.context, self.handle);
        }
    }
    pub(super) fn register(&self, root: &CStr, id: u32) {
        self.send(&context(root, Some(root)), OK);
        let ping = CString::new(format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"ping"}}"#
        ))
        .unwrap();
        self.text(wire::MCP, &ping);
    }
    fn status(&self, project: &str) -> String {
        let args = CString::new(format!(
            r#"{{"project":"{project}","format":"json"}}"#
        ))
        .unwrap();
        let tool = wire::encode_tool(c"index_status", &args).unwrap();
        String::from_utf8(self.send(&tool, OK).unwrap()).unwrap()
    }
}

fn seeded(cache: &Path, root: &CStr) -> String {
    let project = project(root);
    seed_project(cache, root, &project);
    project
}
pub(super) fn seed_project(cache: &Path, root: &CStr, project: &str) {
    let name = CString::new(project).unwrap();
    let db = path_text(&cache.join(format!("{project}.db")));
    // SAFETY: the store copies both strings before it closes.
    unsafe {
        let store = cbm_store_open_path(db.as_ptr());
        assert!(!store.is_null());
        let result =
            cbm_store_upsert_project(store, name.as_ptr(), root.as_ptr());
        cbm_store_close(store);
        assert_eq!(result, 0);
    }
}

pub(super) fn empty(cache: &Path, root: &CStr) -> PathBuf {
    let path = cache.join(format!("{}.db", project(root)));
    fs::File::create(&path).unwrap();
    path
}

impl Watch {
    fn poll(&self) {
        // SAFETY: this watcher is live for the poll.
        unsafe {
            cbm_watcher_poll_once(self.watcher);
        }
    }
    pub(super) fn touch(&self, name: &CStr) {
        // SAFETY: the watcher borrows the name for the call.
        unsafe {
            cbm_watcher_touch(self.watcher, name.as_ptr());
        }
        self.poll();
    }
    fn prune(&self, root: &Path) {
        let name = CString::new(project(&path_text(root))).unwrap();
        fs::remove_dir(root).unwrap();
        for _ in 0..3 {
            self.touch(&name);
        }
        assert_eq!(self.count(), 0);
    }
}

fn with_watch(index: IndexFn, run: impl FnOnce(&Watch, Application)) {
    let watch = Watch::new(index);
    let cfg = AppConfig {
        watcher: watch.watcher.cast(),
        ..config()
    };
    // SAFETY: application is consumed by run before the watcher drops.
    let app = unsafe { Application::configured(&cfg) };
    run(&watch, app);
}

#[test]
fn shared_watch() {
    isolated(|cache| {
        let dir = TempDir::new();
        let root = path_text(&dir.0);
        empty(cache, &root);
        with_watch(noop, |watch, app| {
            let first = app.open(10);
            let second = app.open(11);
            first.register(&root, 7);
            second.register(&root, 7);
            assert_eq!(watch.count(), 1);
            first.cancel();
            assert_eq!(watch.count(), 1);
            second.cancel();
            assert_eq!(watch.count(), 0);
            drop(first);
            assert_eq!(watch.count(), 0);
            drop(second);
            assert_eq!(watch.count(), 0);
        });
    });
}

unsafe extern "C" fn fails(
    _project: *const c_char,
    _root: *const c_char,
    _ctx: Handle,
) -> c_int {
    -1
}

fn contains(status: &str, key: &str, value: &str) {
    let field = format!(r#"\"{key}\":{value}"#);
    assert!(status.contains(&field), "{field} missing from {status}");
}

#[test]
fn watch_status() {
    isolated(|cache| {
        let dir = TempDir::new();
        let other = TempDir::new();
        let root = path_text(&dir.0);
        let own = seeded(cache, &root);
        let other_project = seeded(cache, &path_text(&other.0));
        with_watch(fails, |watch, app| {
            let session = app.open(21);
            session.register(&root, 7);
            assert_eq!(watch.count(), 1);
            let status = session.status(&own);
            contains(&status, "watched", "true");
            contains(&status, "strategy", r#"\"pending\""#);
            contains(&status, "poll_interval_ms", "5000");
            assert!(!status.contains("index_failures"));
            let status = session.status(&other_project);
            contains(&status, "watched", "false");
            contains(&status, "reason", r#"\"not_session_project\""#);
            assert!(
                std::process::Command::new("git")
                    .current_dir(&dir.0)
                    .args(["init", "-q"])
                    .status()
                    .unwrap()
                    .success()
            );
            watch.poll();
            fs::write(dir.0.join("late.py"), "x = 1\n").unwrap();
            let name = CString::new(own.as_str()).unwrap();
            for _ in 0..20 {
                // SAFETY: the watcher and name remain live for the query.
                if unsafe {
                    cbm_watcher_index_failure_count(watch.watcher, name.as_ptr())
                } >= 1
                {
                    break;
                }
                watch.touch(&name);
            }
            contains(&session.status(&own), "index_failures", "1");
            session.cancel();
        });
    });
}

#[test]
fn watch_disabled() {
    isolated(|cache| {
        let dir = TempDir::new();
        let root = path_text(&dir.0);
        let name = seeded(cache, &root);
        // SAFETY: the config contains only defaults.
        let app = unsafe { Application::configured(&config()) };
        let session = app.open(22);
        session.send(&context(&root, Some(&root)), OK);
        let status = session.status(&name);
        contains(&status, "watched", "false");
        contains(&status, "reason", r#"\"watcher_disabled\""#);
        session.cancel();
    });
}

#[test]
fn tree_status() {
    isolated(|cache| {
        let dir = TempDir::new();
        let root = path_text(&dir.0);
        let name = seeded(cache, &root);
        let watch = Watch::new(noop);
        // SAFETY: enable polling before lending the watcher to the app.
        unsafe {
            cbm_watcher_set_poll_non_git(watch.watcher, true);
        }
        let cfg = AppConfig {
            watcher: watch.watcher.cast(),
            ..config()
        };
        // SAFETY: watch outlives app.
        let app = unsafe { Application::configured(&cfg) };
        let session = app.open(23);
        session.register(&root, 7);
        assert_eq!(watch.count(), 1);
        watch.poll();
        let status = session.status(&name);
        contains(&status, "watched", "true");
        contains(&status, "strategy", r#"\"tree\""#);
        session.cancel();
    });
}

#[test]
fn live_watch_teardown() {
    run_isolated(Some(("CBM_WATCHER_PRUNE_GRACE_S", "0")), |cache| {
        let dir = TempDir::new();
        let folder = dir.0.join("root");
        fs::create_dir(&folder).unwrap();
        let root = path_text(&folder);
        let survivor = dir.0.join("survivor");
        fs::create_dir(&survivor).unwrap();
        let outside = path_text(&survivor);
        let name = CString::new(project(&outside)).unwrap();
        empty(cache, &root);
        let db = empty(cache, &outside);
        with_watch(noop, |watch, app| {
            let session = app.open(12);
            session.register(&root, 8);
            assert_eq!(watch.count(), 1);
            // SAFETY: both strings are live while the watcher copies them.
            unsafe {
                cbm_watcher_watch(
                    watch.watcher.cast(),
                    name.as_ptr(),
                    outside.as_ptr(),
                );
            }
            assert_eq!(watch.count(), 2);
            fs::remove_dir(&survivor).unwrap();
            // Application teardown must close this live session, leaving
            // the external watch independent of the freed application.
            std::mem::forget(session);
            drop(app);
            assert_eq!(watch.count(), 1);
            for _ in 0..3 {
                watch.touch(&name);
            }
            assert_eq!(watch.count(), 0);
            assert!(!db.exists());
        });
    });
}

#[test]
fn watch_after_prune() {
    use std::os::unix::fs::DirBuilderExt;
    run_isolated(Some(("CBM_WATCHER_PRUNE_GRACE_S", "0")), |cache| {
        let dir = TempDir::new();
        let folder = dir.0.join("root");
        fs::create_dir(&folder).unwrap();
        let root = path_text(&folder);
        let files = ["", "-wal", "-shm"]
            .map(|suffix| cache.join(format!("{}.db{suffix}", project(&root))));
        for path in &files {
            fs::File::create(path).unwrap();
        }
        with_watch(noop, |watch, app| {
            let first = app.open(13);
            first.register(&root, 9);
            assert_eq!(watch.count(), 1);
            watch.prune(&folder);
            assert!(files.iter().all(|path| !path.exists()));
            fs::DirBuilder::new().mode(0o755).create(&folder).unwrap();
            empty(cache, &root);
            let second = app.open(14);
            second.register(&root, 9);
            assert_eq!(watch.count(), 1);
            drop(first);
            assert_eq!(watch.count(), 1);
            drop(second);
            assert_eq!(watch.count(), 0);
        });
    });
}
