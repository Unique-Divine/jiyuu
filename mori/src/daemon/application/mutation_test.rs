use super::*;

unsafe extern "C" {
    fn cbm_daemon_application_project_mutation_try_begin(
        app: Handle,
        name: *const c_char,
    ) -> bool;
    fn cbm_daemon_application_project_mutation_end(
        app: Handle,
        name: *const c_char,
    );
}

struct Mutation<'a>(&'a Application, &'a CStr);
impl<'a> Mutation<'a> {
    fn begin(app: &'a Application, name: &'a CStr) -> Self {
        // SAFETY: this guard borrows the application and name until end.
        assert!(unsafe {
            cbm_daemon_application_project_mutation_try_begin(
                app.handle.cast(),
                name.as_ptr(),
            )
        });
        Self(app, name)
    }
}
impl Drop for Mutation<'_> {
    fn drop(&mut self) {
        // SAFETY: exactly one end balances the successful try_begin.
        unsafe {
            cbm_daemon_application_project_mutation_end(
                self.0.handle.cast(),
                self.1.as_ptr(),
            );
        }
    }
}

#[test]
fn same_project() {
    fixture(false, &[], |w, app, root| {
        let name = c"mutation-first";
        thread::scope(|scope| {
            let release = Release(w);
            let mutation = Mutation::begin(app, name);
            let job = start(scope, app, name, root);
            // SAFETY: both arguments live through the query.
            wait(||unsafe{cbm_daemon_application_job_subscribers(app.handle,name.as_ptr())}==1);
            let deadline = Instant::now() + Duration::from_millis(100);
            while Instant::now() < deadline {
                assert_eq!(w.count(), 0);
                thread::yield_now();
            }
            drop(mutation);
            wait(|| w.count() == 1);
            drop(release);
            assert_eq!(job.join().unwrap(), 0);
        });
    });
}

#[test]
fn other_project() {
    fixture(false, &[], |w, app, root| {
        let mutation = Mutation::begin(app, c"project-a");
        thread::scope(|scope| {
            let release = Release(w);
            let job = start(scope, app, c"project-b", root);
            wait(|| w.count() == 1);
            drop(release);
            assert_eq!(job.join().unwrap(), 0);
        });
        drop(mutation);
    });
}

#[test]
fn retained_ownership() {
    isolated(|_| {
        // SAFETY: a failed free leaves the caller responsible for releasing
        // the mutation and retrying free. No handle access follows success.
        unsafe {
            let app = cbm_daemon_application_new(null());
            assert!(!app.is_null());
            let key = c"free-contract".as_ptr();
            assert!(cbm_daemon_application_project_mutation_try_begin(
                app.cast(),
                key
            ));
            assert!(!cbm_daemon_application_free_with_timeout(app, 0));
            assert_eq!(cbm_daemon_application_active_jobs(app), 0);
            cbm_daemon_application_project_mutation_end(app.cast(), key);
            assert!(cbm_daemon_application_free_with_timeout(app, TIMEOUT));
        }
    });
}

unsafe extern "C" {
    fn cbm_daemon_ipc_endpoint_new(
        key: *const c_char,
        parent: *const c_char,
    ) -> *mut crate::project_lock::Endpoint;
    fn cbm_daemon_ipc_endpoint_free(
        endpoint: *mut crate::project_lock::Endpoint,
    );
    fn cbm_project_lock_manager_new(endpoint: Handle) -> Handle;
    fn cbm_project_lock_manager_free(manager: *mut Handle) -> c_int;
}

struct Locks {
    endpoint: *mut crate::project_lock::Endpoint,
    external: Handle,
    daemon: Handle,
    worker: Handle,
    probe: Handle,
}

impl Locks {
    fn new(dir: &TempDir) -> Self {
        // SAFETY: the directory outlives the endpoint and all four managers.
        unsafe {
            let endpoint = cbm_daemon_ipc_endpoint_new(
                c"fedcba9876543210".as_ptr(),
                dir.path("").as_ptr(),
            );
            assert!(!endpoint.is_null());
            let manager = || {
                let raw = cbm_project_lock_manager_new(endpoint.cast());
                assert!(!raw.is_null());
                raw
            };
            Self {
                endpoint,
                external: manager(),
                daemon: manager(),
                worker: manager(),
                probe: manager(),
            }
        }
    }
    fn busy(&self, name: &CStr) {
        // SAFETY: the probe manager is live throughout the call.
        assert!(matches!(
            unsafe { Lease::acquire(self.probe, name, None) },
            Err(LeaseError::Busy)
        ));
    }
    fn available(&self, name: &CStr) {
        // SAFETY: this independent manager stays live through release.
        unsafe { Lease::acquire(self.probe, name, None) }
            .unwrap_or_else(|_| panic!("lock held: {name:?}"))
            .release();
    }
    fn block(&self, name: &CStr) -> Block {
        // SAFETY: all external leases are scoped to this fixture.
        Block(Some(
            unsafe { Lease::acquire(self.external, name, Some(TIMEOUT)) }
                .unwrap_or_else(|_| panic!("could not acquire {name:?}")),
        ))
    }
}

struct Block(Option<Lease>);
impl Drop for Block {
    fn drop(&mut self) {
        self.0.take().unwrap().release();
    }
}

impl Drop for Locks {
    fn drop(&mut self) {
        // SAFETY: all requests have joined and released their leases.
        unsafe {
            for manager in [
                &mut self.probe,
                &mut self.worker,
                &mut self.daemon,
                &mut self.external,
            ] {
                assert_eq!(cbm_project_lock_manager_free(manager), 0);
                assert!(manager.is_null());
            }
            cbm_daemon_ipc_endpoint_free(self.endpoint);
        }
    }
}

fn locked(fail_busy: bool, test: impl FnOnce(&Workers, &Application, &Locks)) {
    isolated(|cache| {
        let dir = TempDir::new();
        let locks = Locks::new(&dir);
        let mut workers = Workers::new(cache);
        workers.lock_manager = locks.worker;
        workers.fail_busy = fail_busy;
        workers.complete.store(false, Ordering::Release);
        workers.run(
            AppConfig {
                project_locks: locks.daemon,
                ..config()
            },
            |app| {
                test(&workers, app, &locks);
            },
        );
    });
}

#[test]
fn mutation_lease() {
    locked(false, |_, app, locks| {
        let name = c"daemon-mutation-native-lock";
        let guard = Mutation::begin(app, name);
        locks.busy(name);
        drop(guard);
        locks.available(name);
    });
}

#[test]
fn worker_lease() {
    locked(true, |w, app, locks| {
        let name = c"worker-lock-owner";
        let dir = TempDir::new();
        let root = path_text(&dir.0);
        thread::scope(|scope| {
            let release = Release(w);
            let job = start(scope, app, name, &root);
            wait(|| w.count() == 1 && w.acquired.load(Ordering::Acquire) == 1);
            locks.busy(name);
            drop(release);
            assert_eq!(job.join().unwrap(), 0);
            locks.available(name);
        });
        assert_eq!(w.attempts.load(Ordering::Acquire), 1);
        counts(w, 1, 0);
    });
}

#[test]
fn external_mutation() {
    locked(false, |w, app, locks| {
        let blocked = c"external-blocked";
        let other = c"external-other";
        let dirs = [TempDir::new(), TempDir::new()];
        let [root, second] = dirs.each_ref().map(|dir| path_text(&dir.0));
        thread::scope(|scope| {
            let release = Release(w);
            let external = locks.block(blocked);
            let first = start(scope, app, blocked, &root);
            wait(|| w.count() == 1 && w.attempts.load(Ordering::Acquire) > 0);
            assert_eq!(w.acquired.load(Ordering::Acquire), 0);
            let next = start(scope, app, other, &second);
            wait(|| w.count() == 2 && w.acquired.load(Ordering::Acquire) == 1);
            locks.busy(other);
            drop(release);
            assert_eq!(next.join().unwrap(), 0);
            locks.available(other);
            assert_eq!(w.acquired.load(Ordering::Acquire), 1);
            drop(external);
            wait(|| w.acquired.load(Ordering::Acquire) == 2);
            assert_eq!(first.join().unwrap(), 0);
            locks.available(blocked);
        });
        counts(w, 2, 0);
    });
}

#[test]
fn cancel_lock_wait() {
    locked(false, |w, app, locks| {
        let dir = TempDir::new();
        let root = path_text(&dir.0);
        let name = CString::new(project(&root)).unwrap();
        let session = app.session(37, &root);
        let request = index_frame(&root);
        thread::scope(|scope| {
            let _release = Release(w);
            let external = locks.block(&name);
            let job = spawn(scope, &session, 2, &request);
            subscribers(app, &root, 1);
            wait(|| w.count() == 1 && w.attempts.load(Ordering::Acquire) > 0);
            assert_eq!(w.acquired.load(Ordering::Acquire), 0);
            session.cancel();
            subscribers(app, &root, 0);
            wait(|| job.is_finished() && app.active() == 0);
            assert_eq!(job.join().unwrap(), (CANCELLED, None));
            assert_eq!(w.acquired.load(Ordering::Acquire), 0);
            drop(external);
            locks.available(&name);
        });
        counts(w, 1, 1);
    });
}

fn adr_wait(cancel: bool) {
    isolated(|cache| {
        let dir = TempDir::new();
        let root = path_text(&dir.0);
        let name = project(&root);
        if !cancel {
            watch_test::seed_project(cache, &root, &name);
        }
        let workers = Workers::new(cache);
        workers.complete.store(false, Ordering::Release);
        workers.run(config(), |app| {
            let id = if cancel { 35 } else { 33 };
            let index = app.session(id, &root);
            let writer = app.session(id + 1, &root);
            let request = index_frame(&root);
            let content = if cancel { "x" } else { "serialized ADR" };
            let args = CString::new(format!(
                r#"{{"project":"{name}","mode":"update","content":"{content}"}}"#
            ))
            .unwrap();
            let update = wire::encode_tool(c"manage_adr", &args).unwrap();
            thread::scope(|scope| {
                let release = Release(&workers);
                let job = spawn(scope, &index, 3, &request);
                subscribers(app, &root, 1);
                wait(|| workers.count() == 1);
                let mutation = spawn(scope, &writer, 4, &update);
                let deadline = Instant::now() + Duration::from_millis(100);
                while Instant::now() < deadline {
                    assert!(!mutation.is_finished());
                    thread::yield_now();
                }
                if cancel {
                    writer.cancel();
                    wait(|| mutation.is_finished());
                    assert_eq!(workers.cancelled(), 0);
                }
                drop(release);
                assert_eq!(job.join().unwrap().0, OK);
                let result = mutation.join().unwrap();
                if cancel {
                    assert_eq!(result, (CANCELLED, None));
                } else {
                    assert_eq!(result.0, OK);
                    assert!(
                        String::from_utf8(result.1.unwrap())
                            .unwrap()
                            .contains("updated")
                    );
                }
            });
            if !cancel {
                let db = path_text(&cache.join(format!("{name}.db")));
                let key = CString::new(name).unwrap();
                let mut row = crate::store_adr_ffi::Adr::default();
                // SAFETY: the query borrows the store and strings. Copy the
                // content before freeing the row and closing the store.
                let value = unsafe {
                    let store = crate::store_api::open_path_query(db.as_ptr());
                    assert!(!store.is_null());
                    let rc =
                        crate::store_api::adr_get(store, key.as_ptr(), &mut row);
                    let content = borrow(row.fields[1]).map(CStr::to_owned);
                    crate::store_api::adr_free(&mut row);
                    crate::store_api::close(store);
                    assert_eq!(rc, 0);
                    content
                };
                assert_eq!(value.as_deref(), Some(c"serialized ADR"));
            }
        });
    });
}

#[test]
fn serialized_adr() {
    adr_wait(false);
}

#[test]
fn cancel_adr_wait() {
    adr_wait(true);
}
