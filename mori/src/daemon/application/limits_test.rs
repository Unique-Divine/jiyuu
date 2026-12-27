use super::*;
use crate::daemon_application::{
    index::BUSY_QUEUE_WAITS, jobs::FAIL_NEXT_THREAD,
};
unsafe extern "C" {
    fn cbm_graph_mem_drop_idle();
}
use crate::store_graph_mem_ffi::TEST_CACHE_BYTES;

const BUDGET: usize = 4099;

fn start<'scope, 'env: 'scope>(
    scope: &'scope thread::Scope<'scope, 'env>,
    app: &'scope Application,
    name: &'scope CStr,
    root: &'scope CStr,
) -> thread::ScopedJoinHandle<'scope, c_int> {
    let index = Index(app);
    scope.spawn(move || index.run(name, root))
}

#[test]
fn rollback() {
    isolated(|cache| {
        let w = Workers::new(cache);
        let root = TempDir::new();
        let path = path_text(&root.0);
        w.run(config(), |app| {
            FAIL_NEXT_THREAD.store(true, Ordering::Release);
            assert!(app.index(c"thread-start", &path) < 0);
            assert_eq!(app.active(), 0);
            // SAFETY: the name and application stay live for this query.
            assert_eq!(
                unsafe {
                    cbm_daemon_application_job_subscribers(
                        app.handle,
                        c"thread-start".as_ptr(),
                    )
                },
                0
            );
            assert_eq!(app.index(c"thread-start", &path), 0);
        });
        counts(&w, 1, 0);
    });
}

#[test]
fn queue_at_limit() {
    isolated(|cache| {
        let dirs = [TempDir::new(), TempDir::new()];
        let [first, second] = dirs.each_ref().map(|dir| path_text(&dir.0));
        let w = Workers::new(cache);
        w.complete.store(false, Ordering::Release);
        w.run(AppConfig{physical_job_limit:1,..config()},|app|{
            let session=app.open(51);
            let frame=index_frame(&second);
            thread::scope(|scope|{
                let release=Release(&w);
                let occupying=start(scope,app,c"cap-first",&first);
                // SAFETY: this application stays live through the scoped job.
                wait(||unsafe{cbm_daemon_application_job_subscribers(app.handle,c"cap-first".as_ptr())}==1);
                wait(||w.count()==1);
                assert_eq!(app.index(c"cap-second",&second),1);
                session.send(&context(&second,Some(&second)),OK);
                let baseline=BUSY_QUEUE_WAITS.load(Ordering::Acquire);
                let queued=spawn(scope,&session,2,&frame);
                wait(||BUSY_QUEUE_WAITS.load(Ordering::Acquire)>baseline);
                assert_eq!(w.count(),1);
                drop(release);
                let (status,reply)=queued.join().unwrap();
                assert_eq!(status,OK);
                let reply=String::from_utf8(reply.unwrap()).unwrap();
                assert!(reply.contains("indexed")&&!reply.contains("physical index job limit"));
                occupying.join().unwrap();
            });
        });
        counts(&w, 2, 0);
    });
}

#[test]
fn default_capacity() {
    isolated(|cache| {
        let dirs = [(); 5].map(|_| TempDir::new());
        let paths = dirs.each_ref().map(|dir| path_text(&dir.0));
        let names = [0, 1, 2, 3, 4]
            .map(|i| CString::new(format!("default-cap-{i}")).unwrap());
        let w = Workers::new(cache);
        w.complete.store(false, Ordering::Release);
        w.run(
            AppConfig {
                memory_budget: BUDGET,
                ..config()
            },
            |app| {
                thread::scope(|scope| {
                    let _release = Release(&w);
                    let jobs = [0, 1, 2, 3]
                        .map(|i| start(scope, app, &names[i], &paths[i]));
                    wait(|| app.active() == 4 && w.count() == 4);
                    assert_eq!(app.index(&names[4], &paths[4]), 1);
                    app.shutdown();
                    for job in jobs {
                        job.join().unwrap();
                    }
                });
            },
        );
        counts(&w, 4, 4);
        for budget in w.budgets.into_inner().unwrap() {
            assert!((1..=4).any(|n| budget == BUDGET / n));
            assert!(budget <= BUDGET);
        }
    });
}

#[test]
fn active_slices() {
    isolated(|cache| {
        let dirs = [TempDir::new(), TempDir::new()];
        let paths = dirs.each_ref().map(|dir| path_text(&dir.0));
        let w = Workers::new(cache);
        w.complete.store(false, Ordering::Release);
        w.run(
            AppConfig {
                memory_budget: BUDGET,
                ..config()
            },
            |app| {
                thread::scope(|scope| {
                    let release = Release(&w);
                    let a = start(scope, app, c"slice-first", &paths[0]);
                    wait(|| w.count() == 1);
                    let b = start(scope, app, c"slice-second", &paths[1]);
                    wait(|| w.count() == 2);
                    drop(release);
                    assert_eq!(a.join().unwrap(), 0);
                    assert_eq!(b.join().unwrap(), 0);
                });
            },
        );
        assert_eq!(w.budgets.into_inner().unwrap(), [BUDGET, BUDGET / 2]);
    });
}

#[test]
fn graph_cache() {
    isolated(|_| {
        const MIB: usize = 1024 * 1024;
        const TOTAL: usize = 1000 * MIB;
        let cfg = AppConfig {
            memory_budget: TOTAL,
            ..config()
        };
        // SAFETY: the config only sets an integer budget. This child owns
        // its entire cache and the application remains live for each query.
        unsafe {
            cbm_graph_mem_drop_idle();
            let app = Application::configured(&cfg);
            for (cached, expected) in
                [(0, TOTAL), (200 * MIB, TOTAL - 200 * MIB), (TOTAL + 5, 1)]
            {
                TEST_CACHE_BYTES.store(cached, Ordering::Relaxed);
                assert_eq!(
                    cbm_daemon_application_worker_memory_budget_bytes(
                        app.handle
                    ),
                    expected
                );
            }
            TEST_CACHE_BYTES.store(0, Ordering::Relaxed);
            app.shutdown();
        }
    });
}
