use super::*;

unsafe extern "C" {
    fn cbm_daemon_application_watcher_index(
        name: *const c_char,
        root: *const c_char,
        app: Handle,
    ) -> c_int;
}

struct Race<'a> {
    cache: &'a std::path::Path,
    db: &'a std::path::Path,
    settings: Option<&'a Settings>,
    app: &'a Application,
    workers: &'a Workers,
    watch: &'a Watch,
    root: &'a CStr,
    name: CString,
}

fn race(id: u64, auto: Option<bool>, run: impl FnOnce(&Race<'_>, Session<'_>)) {
    race_with(id, auto, noop, run);
}
fn race_with(
    id: u64,
    auto: Option<bool>,
    callback: IndexFn,
    run: impl FnOnce(&Race<'_>, Session<'_>),
) {
    isolated(|cache| {
        let dir = TempDir::new();
        let root = path_text(&dir.0);
        let db = watch_test::empty(cache, &root);
        let settings = auto.map(|enabled| {
            Settings::new(
                cache,
                &[(c"auto_watch", if enabled { c"true" } else { c"false" })],
            )
        });
        let watch = Watch::new(callback);
        let workers = Workers::new(cache);
        workers.complete.store(false, Ordering::Release);
        let cfg = AppConfig {
            watcher: watch.watcher.cast(),
            config: settings.as_ref().map_or(ptr::null_mut(), |s| s.0),
            ..config()
        };
        workers.run(cfg, |app| {
            let _release = Release(&workers);
            let session = app.open(id);
            session.register(&root, if auto.is_some() { 19 } else { 17 });
            assert_eq!(watch.count(), i32::from(auto.unwrap_or(true)));
            let fixture = Race {
                cache,
                db: &db,
                settings: settings.as_ref(),
                app,
                workers: &workers,
                watch: &watch,
                root: &root,
                name: CString::new(project(&root)).unwrap(),
            };
            run(&fixture, session);
        });
    });
}

impl Index<'_> {
    fn watch(self, name: &CStr, root: &CStr) -> c_int {
        // SAFETY: the job thread borrows the app and both strings.
        unsafe {
            cbm_daemon_application_watcher_index(
                name.as_ptr(),
                root.as_ptr(),
                self.0.handle.cast(),
            )
        }
    }
}

impl Race<'_> {
    fn owners(&self) -> usize {
        // SAFETY: this fixture keeps the application and name alive.
        unsafe {
            cbm_daemon_application_job_subscribers(
                self.app.handle,
                self.name.as_ptr(),
            )
        }
    }
    fn callback<'s, 'env: 's>(
        &'s self,
        scope: &'s thread::Scope<'s, 'env>,
    ) -> thread::ScopedJoinHandle<'s, c_int> {
        let index = Index(self.app);
        let name = &self.name;
        let root = self.root;
        scope.spawn(move || index.watch(name, root))
    }
}

#[test]
fn cancel_keeps_watch() {
    race(3021, Some(true), |r, session| {
        let w = r.workers;
        let request = index_frame(r.root);
        thread::scope(|scope| {
            let _release = Release(w);
            let job = spawn(scope, &session, 8201, &request);
            wait(|| r.owners() == 1 && w.count() == 1);
            let args: serde_json::Value =
                serde_json::from_slice(w.starts.lock().unwrap()[0].as_bytes())
                    .unwrap();
            assert!(matches!(
                args.get("_cbm_background"),
                None | Some(serde_json::Value::Bool(false))
            ));
            session.cancel_request(8201);
            wait(|| job.is_finished());
            assert_eq!(job.join().unwrap(), (CANCELLED, None));
            assert_eq!(r.watch.count(), 1);
            let ping = wire::encode_text(
                wire::MCP,
                cr#"{"jsonrpc":"2.0","id":3021,"method":"ping"}"#,
            )
            .unwrap();
            let (status, reply) = session.tagged(8202, &ping);
            assert_eq!(status, OK);
            assert!(
                String::from_utf8(reply.unwrap())
                    .unwrap()
                    .contains(r#""id":3021"#)
            );
            assert_eq!(r.watch.count(), 1);
            wait(|| {
                w.cancelled() == 1 && w.destroys.load(Ordering::Acquire) == 1
            });
            counts(w, 1, 1);
        });
    });
}

#[test]
fn before_start() {
    race(3022, Some(true), |r, session| {
        let request = index_frame(r.root);
        thread::scope(|scope| {
            let _release = Release(r.workers);
            HOLD_BEFORE_START.store(true, Ordering::Release);
            let held = Held;
            let job = spawn(scope, &session, 8301, &request);
            wait(|| r.owners() == 1);
            session.cancel_request(8301);
            wait(|| job.is_finished());
            drop(held);
            assert_eq!(job.join().unwrap(), (CANCELLED, None));
            assert_eq!(r.watch.count(), 1);
        });
        drop(session);
        r.app.shutdown();
        counts(r.workers, 0, 0);
    });
}

#[test]
fn disconnect_drops_watch() {
    race(39, None, |r, session| {
        let request = index_frame(r.root);
        thread::scope(|scope| {
            let _release = Release(r.workers);
            let job = spawn(scope, &session, 3, &request);
            wait(|| r.workers.count() == 1);
            session.cancel();
            assert_eq!(r.watch.count(), 0);
            wait(|| job.is_finished());
            assert_eq!(job.join().unwrap(), (CANCELLED, None));
            assert_eq!(r.watch.count(), 0);
            // Keep Release alive until cancellation has reached the worker.
            wait(|| r.workers.destroys.load(Ordering::Acquire) == 1);
        });
        counts(r.workers, 1, 1);
    });
}

#[test]
fn late_callback() {
    race(40, Some(true), |r, session| {
        let (ready, paused) = std::sync::mpsc::channel();
        let (resume, go) = std::sync::mpsc::channel();
        thread::scope(|scope| {
            let index = Index(r.app);
            let name = &r.name;
            let root = r.root;
            let job = scope.spawn(move || {
                ready.send(()).unwrap();
                go.recv_timeout(Duration::from_secs(10)).unwrap();
                index.watch(name, root)
            });
            paused.recv_timeout(Duration::from_secs(10)).unwrap();
            session.cancel();
            assert_eq!(r.watch.count(), 0);
            resume.send(()).unwrap();
            r.workers.complete.store(true, Ordering::Release);
            wait(|| job.is_finished());
            assert_eq!(job.join().unwrap(), 1);
            assert_eq!(r.workers.count(), 0);
            assert_eq!(r.app.active(), 0);
        });
    });
}

#[test]
fn drain_watch() {
    race(41, Some(true), |r, session| {
        let w = r.workers;
        thread::scope(|scope| {
            let _release = Release(w);
            let job = r.callback(scope);
            wait(|| w.count() == 1);
            let args: serde_json::Value =
                serde_json::from_slice(w.starts.lock().unwrap()[0].as_bytes())
                    .unwrap();
            assert_eq!(args["_cbm_background"], true);
            assert_eq!(r.app.active(), 1);
            session.cancel();
            assert_eq!(r.watch.count(), 0);
            wait(|| w.cancelled() == 1 && job.is_finished());
            assert_eq!(job.join().unwrap(), 1);
            assert_eq!(r.app.active(), 0);
            counts(w, 1, 1);
        });
    });
}

#[test]
fn exact_owners() {
    race(42, Some(true), |r, session| {
        let second = r.app.open(43);
        let _unrelated = r.app.open(44);
        second.register(r.root, 20);
        assert_eq!(r.watch.count(), 1);
        thread::scope(|scope| {
            let _release = Release(r.workers);
            let job = r.callback(scope);
            wait(|| r.workers.count() == 1);
            assert_eq!(r.owners(), 2);
            drop(session);
            assert_eq!(r.watch.count(), 1);
            assert_eq!(r.owners(), 1);
            assert_eq!(r.workers.cancelled(), 0);
            drop(second);
            assert_eq!(r.watch.count(), 0);
            assert_eq!(r.owners(), 0);
            wait(|| r.workers.cancelled() == 1 && job.is_finished());
            assert_eq!(job.join().unwrap(), 1);
            counts(r.workers, 1, 1);
        });
    });
}

#[path = "ownership_test.rs"]
mod ownership_test;

#[path = "target_test.rs"]
mod target_test;

#[path = "snapshot_test.rs"]
mod snapshot_test;
