use super::*;
use std::fs;
use std::path::{Path, PathBuf};

unsafe extern "C" {
    fn cbm_workspace_grant_add(
        cache: *const c_char,
        home: *const c_char,
        path: *const c_char,
        sensitive: bool,
        broad: bool,
        err: *mut c_char,
        size: usize,
    ) -> bool;
    fn cbm_workspace_grant_path(
        cache: *const c_char,
        out: *mut c_char,
        size: usize,
    ) -> bool;
}

#[test]
fn japanese_root() {
    isolated(|cache| {
        let dir = TempDir::new();
        let path = dir.0.join("cbm-app-ui-index-日本語");
        fs::create_dir(&path).unwrap();
        let w = Workers::new(cache);
        w.run(config(), |app| {
            assert_eq!(app.index(c"", &path_text(&path)), 0)
        });
        counts(&w, 1, 0);
    });
}

fn initialize(session: &Session<'_>, root: &CStr) {
    session.send(&context(root, Some(root)), OK);
    admission_test::initialize(session);
}

#[test]
fn full_sessions() {
    fixture(
        false,
        &[
            (c"auto_index", c"true"),
            (c"auto_watch", c"false"),
            (c"index_max_files", c"3"),
            (c"index_max_source_mb", c"4"),
            (c"index_max_rss_mb", c"64"),
            (c"index_max_duration_seconds", c"7"),
        ],
        |w, app, root| {
            let [first, second, scout, hook] =
                [4110, 4111, 4112, 4113].map(|id| app.open(id));
            let canonical =
                path_text(&fs::canonicalize(root.to_str().unwrap()).unwrap());
            scout.send(
                &wire::encode_context(root, Some(root), 2, None, None).unwrap(),
                OK,
            );
            admission_test::initialize(&scout);
            hook.send(
                &wire::encode_context(
                    root,
                    Some(root),
                    0,
                    Some(c"SessionStart"),
                    Some(c"copilot"),
                )
                .unwrap(),
                OK,
            );
            admission_test::initialize(&hook);
            assert_eq!(w.count(), 0);
            subscribers(app, &canonical, 0);
            initialize(&first, root);
            subscribers(app, &canonical, 1);
            wait(|| w.count() == 1);
            let args: serde_json::Value =
                serde_json::from_slice(w.starts.lock().unwrap()[0].as_bytes())
                    .unwrap();
            assert_eq!(args["_cbm_background"], true);
            let policy = &args["_cbm_index_policy"];
            assert_eq!(policy["index_max_files"], "3");
            assert_eq!(policy["index_max_source_mb"], "4");
            assert_eq!(policy["index_max_rss_mb"], "64");
            assert_eq!(policy["index_max_duration_seconds"], "7");
            initialize(&second, root);
            subscribers(app, &canonical, 2);
            assert_eq!(app.active(), 1);
            assert_eq!(w.count(), 1);
            for session in [scout, hook] {
                session.cancel();
            }
            subscribers(app, &canonical, 2);
            assert_eq!(w.cancelled(), 0);
            first.cancel();
            drop(first);
            subscribers(app, &canonical, 1);
            assert_eq!(w.cancelled(), 0);
            second.cancel();
            drop(second);
            wait(|| {
                w.cancelled() == 1
                    && w.destroys.load(Ordering::Acquire) == 1
                    && app.active() == 0
            });
        },
    );
}

fn roots(run: impl FnOnce(&Path, &Path, &Path)) {
    isolated(|cache| {
        let ordinary = TempDir::new();
        let home = fs::canonicalize(std::env::var_os("HOME").unwrap()).unwrap();
        run(
            &cache.canonicalize().unwrap(),
            &home,
            &ordinary.0.canonicalize().unwrap(),
        );
    });
}

fn approve(cache: &Path, home: &CStr) {
    let mut error = [0; 1024];
    // SAFETY: grant uses live paths and a writable error buffer.
    assert!(unsafe {
        cbm_workspace_grant_add(
            path_text(cache).as_ptr(),
            home.as_ptr(),
            home.as_ptr(),
            true,
            false,
            error.as_mut_ptr(),
            error.len(),
        )
    });
}

#[test]
fn sensitive_index() {
    roots(|cache, home, ordinary| {
        for dir in [home, ordinary] {
            fs::File::create(dir.join("tracked.c")).unwrap();
        }
        let home = path_text(home);
        let settings = Settings::new(
            cache,
            &[(c"auto_index", c"true"), (c"auto_watch", c"false")],
        );
        let w = Workers::new(cache);
        w.complete.store(false, Ordering::Release);
        w.run(
            AppConfig {
                config: settings.0,
                ..config()
            },
            |app| {
                let _release = Release(&w);
                let [denied, normal, allowed] =
                    [4030, 4031, 4032].map(|id| app.open(id));
                initialize(&denied, &home);
                assert_eq!(w.count(), 0);
                assert_eq!(app.active(), 0);
                initialize(&normal, &path_text(ordinary));
                wait(|| w.count() == 1);
                assert_eq!(app.active(), 1);
                normal.cancel();
                drop(normal);
                wait(|| {
                    w.cancelled() == 1
                        && w.destroys.load(Ordering::Acquire) == 1
                        && app.active() == 0
                });
                approve(cache, &home);
                initialize(&allowed, &home);
                wait(|| w.count() == 2);
                assert_eq!(app.active(), 1);
                for s in [denied, allowed] {
                    s.cancel();
                }
                wait(|| {
                    w.cancelled() == 2
                        && w.destroys.load(Ordering::Acquire) == 2
                        && app.active() == 0
                });
            },
        );
    });
}

fn workspace_watch(
    cache: &Path,
    permanent: bool,
    run: impl FnOnce(&Application, &Watch),
) {
    let settings = Settings::new(
        cache,
        &[(c"auto_index", c"false"), (c"auto_watch", c"true")],
    );
    let watch = Watch::new(noop);
    let cfg = AppConfig {
        config: settings.0,
        watcher: watch.watcher.cast(),
        ..config()
    };
    // SAFETY: the watcher and settings outlive this application.
    let app = unsafe { Application::configured(&cfg) };
    // SAFETY: no session opened yet.
    unsafe {
        cbm_daemon_application_set_permanent(app.handle, permanent);
    }
    run(&app, &watch);
    app.shutdown();
}

#[test]
fn sensitive_watch() {
    roots(|cache, home, ordinary| {
        let home = path_text(home);
        let ordinary = path_text(ordinary);
        watch_test::empty(cache, &home);
        watch_test::empty(cache, &ordinary);
        workspace_watch(cache, false, |app, watch| {
            let [denied, normal, allowed] =
                [4033, 4034, 4035].map(|id| app.open(id));
            initialize(&denied, &home);
            assert_eq!(watch.count(), 0);
            initialize(&normal, &ordinary);
            assert_eq!(watch.count(), 1);
            drop(normal);
            assert_eq!(watch.count(), 0);
            approve(cache, &home);
            initialize(&allowed, &home);
            assert_eq!(watch.count(), 1);
            drop(denied);
            drop(allowed);
            assert_eq!(watch.count(), 0);
        });
    });
}

#[test]
fn permanent_revoke() {
    roots(|cache, home, _| {
        let home = path_text(home);
        watch_test::empty(cache, &home);
        approve(cache, &home);
        let mut path = [0; 1024];
        // SAFETY: the grant resolver writes a terminated path on success.
        let grant = unsafe {
            assert!(cbm_workspace_grant_path(
                path_text(cache).as_ptr(),
                path.as_mut_ptr(),
                path.len()
            ));
            PathBuf::from(CStr::from_ptr(path.as_ptr()).to_str().unwrap())
        };
        workspace_watch(cache, true, |app, watch| {
            let session = app.open(4036);
            initialize(&session, &home);
            assert_eq!(watch.count(), 1);
            fs::remove_file(grant).unwrap();
            session.text(
                wire::MCP,
                cr#"{"jsonrpc":"2.0","id":4136,"method":"ping"}"#,
            );
            assert_eq!(watch.count(), 0);
        });
    });
}
