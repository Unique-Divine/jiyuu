use super::*;
use crate::daemon_application::watches::{
    NamedWatch, cbm_daemon_application_named_watches_match,
    cbm_daemon_application_reconcile_named_watches,
};

impl Race<'_> {
    pub(super) fn permanent(&self) {
        // SAFETY: the test owns the live application.
        unsafe {
            cbm_daemon_application_set_permanent(self.app.handle, true);
        }
    }
    fn reconcile(&self, entries: &mut [NamedWatch]) -> bool {
        let ptr = if entries.is_empty() {
            ptr::null_mut()
        } else {
            entries.as_mut_ptr()
        };
        // SAFETY: entries borrow this fixture's strings for the call.
        unsafe {
            cbm_daemon_application_reconcile_named_watches(
                self.app.handle,
                ptr,
                entries.len(),
                ptr::null_mut(),
            )
        }
    }
    fn matches(&self, entry: &NamedWatch) -> bool {
        // SAFETY: the entry and its strings are live for the call.
        unsafe {
            cbm_daemon_application_named_watches_match(self.app.handle, entry, 1)
        }
    }
    pub(super) fn auto_watch(&self, value: &CStr) {
        self.setting(c"auto_watch", value);
    }
    pub(super) fn setting(&self, key: &CStr, value: &CStr) {
        let config = self.settings.unwrap().0;
        // SAFETY: the fixture owns this configuration and both strings.
        assert_eq!(
            unsafe {
                cbm_config_set(config.cast(), key.as_ptr(), value.as_ptr())
            },
            0
        );
    }
    fn disconnect(&self, session: Session<'_>) {
        self.permanent();
        assert_eq!(self.watch.count(), 1);
        session.cancel();
        assert_eq!(self.watch.count(), 1);
        drop(session);
        assert_eq!(self.watch.count(), 1);
    }
}

#[test]
fn permanent_index() {
    race(47, Some(true), |r, session| {
        r.disconnect(session);
        thread::scope(|scope| {
            let _release = Release(r.workers);
            let job = r.callback(scope);
            wait(|| r.workers.count() == 1);
            assert_eq!(r.watch.count(), 1);
            r.workers.complete.store(true, Ordering::Release);
            wait(|| job.is_finished());
            assert_eq!(job.join().unwrap(), 0);
            assert_eq!(r.workers.destroys.load(Ordering::Acquire), 1);
            assert_eq!(r.watch.count(), 1);
        });
    });
}

#[test]
fn named_snapshot() {
    race(57, Some(true), |r, session| {
        r.permanent();
        let entry = || NamedWatch {
            project: r.name.as_ptr(),
            root: r.root.as_ptr(),
            pending: false,
        };
        assert!(r.reconcile(&mut [entry()]));
        assert!(!r.reconcile(&mut [entry(), entry()]));
        drop(session);
        assert_eq!(r.watch.count(), 1);
        thread::scope(|scope| {
            let _release = Release(r.workers);
            let watch = r.callback(scope);
            wait(|| r.workers.count() == 1);
            let index = Index(r.app);
            let name = &r.name;
            let root = r.root;
            let explicit = scope.spawn(move || index.run(name, root));
            wait(|| r.owners() == 2);
            r.workers.complete.store(true, Ordering::Release);
            assert_eq!(watch.join().unwrap(), 0);
            assert_eq!(explicit.join().unwrap(), 0);
            assert_eq!(r.workers.count(), 1);
        });
        watch_test::seed_project(r.cache, r.root, r.name.to_str().unwrap());
        r.auto_watch(c"false");
        assert_eq!(Index(r.app).watch(&r.name, r.root), 1);
        r.auto_watch(c"true");
        assert!(!r.matches(&entry()));
        assert!(r.reconcile(&mut [entry()]));
        assert!(r.matches(&entry()));
        assert!(r.reconcile(&mut []));
        assert_eq!(r.watch.count(), 0);
        assert_eq!(Index(r.app).watch(&r.name, r.root), 1);
    });
}

#[test]
fn unlisted() {
    race(58, Some(true), |r, session| {
        r.permanent();
        assert!(r.reconcile(&mut []));
        assert_eq!(r.watch.count(), 1);
        drop(session);
        assert_eq!(r.watch.count(), 0);
    });
}

#[test]
fn deleted_db() {
    race(48, Some(true), |r, session| {
        r.workers.complete.store(true, Ordering::Release);
        r.disconnect(session);
        std::fs::remove_file(r.db).unwrap();
        assert_eq!(Index(r.app).watch(&r.name, r.root), 1);
        assert_eq!(r.workers.count(), 0);
        assert_eq!(r.watch.count(), 0);
    });
}

#[test]
fn rebuilding_db() {
    race(49, Some(true), |r, session| {
        r.disconnect(session);
        thread::scope(|scope| {
            let _release = Release(r.workers);
            let first = r.callback(scope);
            wait(|| r.workers.count() == 1);
            std::fs::remove_file(r.db).unwrap();
            let second = r.callback(scope);
            wait(|| r.owners() == 2 || second.is_finished());
            assert_eq!(r.owners(), 2);
            assert!(!second.is_finished());
            assert_eq!(r.watch.count(), 1);
            r.workers.complete.store(true, Ordering::Release);
            wait(|| first.is_finished() && second.is_finished());
            assert_eq!(first.join().unwrap(), 0);
            assert_eq!(second.join().unwrap(), 0);
            assert_eq!(r.workers.count(), 1);
            assert_eq!(r.owners(), 0);
            assert_eq!(r.watch.count(), 1);
        });
    });
}

#[test]
fn late_session() {
    race(45, Some(true), |r, session| {
        let _unrelated = r.app.open(46);
        thread::scope(|scope| {
            let _release = Release(r.workers);
            let job = r.callback(scope);
            wait(|| r.workers.count() == 1);
            assert_eq!(r.owners(), 1);
            let late = r.app.open(47);
            late.register(r.root, 47);
            assert_eq!(r.watch.count(), 1);
            assert_eq!(r.owners(), 2);
            drop(session);
            assert_eq!(r.owners(), 1);
            assert_eq!(r.workers.cancelled(), 0);
            drop(late);
            wait(|| r.workers.cancelled() == 1 && job.is_finished());
            assert_eq!(job.join().unwrap(), 1);
        });
    });
}
