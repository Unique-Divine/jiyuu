use super::*;

fn tool(json: String) -> Vec<u8> {
    wire::encode_tool(c"index_repository", &CString::new(json).unwrap()).unwrap()
}

fn index_frame(root: &CStr) -> Vec<u8> {
    tool(format!(r#"{{"repo_path":"{}"}}"#, root.to_str().unwrap()))
}

fn subscribers(app: &Application, root: &CStr, expected: usize) {
    let name = CString::new(project(root)).unwrap();
    // SAFETY: name and application remain live during each query.
    wait(||unsafe{cbm_daemon_application_job_subscribers(app.handle,name.as_ptr())}==expected);
}

type Reply = (c_int, Option<Vec<u8>>);

fn indexed((status, reply): Reply) {
    assert_eq!(status, OK);
    assert!(
        String::from_utf8(reply.unwrap())
            .unwrap()
            .contains("indexed")
    );
}

fn spawn<'scope, 'env: 'scope>(
    scope: &'scope thread::Scope<'scope, 'env>,
    session: &'scope Session<'_>,
    token: u64,
    frame: &'scope [u8],
) -> thread::ScopedJoinHandle<'scope, Reply> {
    let request = Request(session);
    scope.spawn(move || request.call(token, frame))
}

fn counts(w: &Workers, jobs: usize, cancels: i32) {
    assert_eq!(w.count(), jobs);
    assert_eq!(w.cancelled(), cancels);
    assert_eq!(w.destroys.load(Ordering::Acquire), jobs as i32);
}

#[test]
fn equivalent_requests() {
    fixture(false, &[], |w, app, root| {
        let first = app.session(21, root);
        let second = app.session(22, root);
        let path = root.to_str().unwrap();
        let a = tool(format!(
            r#"{{"repo_path":"{path}","mode":"full","persistence":false}}"#
        ));
        let b = tool(format!(
            r#"{{ "persistence" : false, "repo_path" : "{path}" }}"#
        ));
        thread::scope(|scope| {
            let release = Release(w);
            let one = spawn(scope, &first, 3, &a);
            subscribers(app, root, 1);
            let two = spawn(scope, &second, 4, &b);
            subscribers(app, root, 2);
            drop(release);
            indexed(one.join().unwrap());
            indexed(two.join().unwrap());
        });
        counts(w, 1, 0);
    });
}

#[test]
fn detach_request() {
    fixture(false, &[], |w, app, root| {
        let first = app.session(3011, root);
        let second = app.session(3012, root);
        let frame = index_frame(root);
        thread::scope(|scope| {
            let release = Release(w);
            let one = spawn(scope, &first, 8101, &frame);
            subscribers(app, root, 1);
            let two = spawn(scope, &second, 8102, &frame);
            subscribers(app, root, 2);
            first.cancel_request(8101);
            subscribers(app, root, 1);
            wait(|| one.is_finished());
            assert_eq!(w.cancelled(), 0);
            assert_eq!(one.join().unwrap(), (CANCELLED, None));
            drop(release);
            indexed(two.join().unwrap());
        });
        counts(w, 1, 0);
    });
}

#[test]
fn final_session() {
    fixture(false, &[], |w, app, root| {
        let first = app.session(31, root);
        let second = app.session(32, root);
        let frame = index_frame(root);
        thread::scope(|scope| {
            let _release = Release(w);
            let one = spawn(scope, &first, 3, &frame);
            let two = spawn(scope, &second, 4, &frame);
            subscribers(app, root, 2);
            wait(|| w.count() == 1);
            first.cancel();
            subscribers(app, root, 1);
            assert_eq!(w.cancelled(), 0);
            second.cancel();
            // The requests return before the job thread cancels the worker.
            wait(|| w.cancelled() == 1);
            wait(|| one.is_finished() && two.is_finished());
            assert_eq!(one.join().unwrap(), (CANCELLED, None));
            assert_eq!(two.join().unwrap(), (CANCELLED, None));
        });
        wait(|| w.destroys.load(Ordering::Acquire) == 1);
        counts(w, 1, 1);
    });
}

#[test]
fn sticky_disconnect() {
    fixture(false, &[], |w, app, root| {
        w.complete.store(true, Ordering::Release);
        let cancelled = app.session(37, root);
        let healthy = app.session(38, root);
        let frame = index_frame(root);
        cancelled.cancel();
        assert_eq!(cancelled.send(&frame, REJECTED), None);
        assert_eq!(w.count(), 0);
        indexed(healthy.tagged(4, &frame));
        counts(w, 1, 0);
    });
}

#[test]
fn fresh_generation() {
    fixture(false, &[], |w, app, root| {
        for text in ["stale-generation", "fresh-generation"] {
            let reply = CString::new(format!(
                r#"{{"content":[{{"type":"text","text":"{text}"}}]}}"#
            ))
            .unwrap();
            w.script.lock().unwrap().push_back(Outcome::Reply(reply));
        }
        w.hold_destroy.store(true, Ordering::Release);
        w.complete.store(true, Ordering::Release);
        let sessions: Vec<_> =
            (51..=67).map(|id| app.session(id, root)).collect();
        let frame = index_frame(root);
        thread::scope(|scope| {
            let release = Release(w);
            let mut prior = Vec::new();
            for (i, session) in sessions[..16].iter().enumerate() {
                prior.push(spawn(
                    scope,
                    session,
                    app.token.fetch_add(1, Ordering::Relaxed),
                    &frame,
                ));
                subscribers(app, root, i + 1);
            }
            wait(|| w.destroys.load(Ordering::Acquire) == 1);
            drop(release);
            wait(|| app.active() == 0);
            let fresh =
                String::from_utf8(sessions[16].send(&frame, OK).unwrap())
                    .unwrap();
            assert!(fresh.contains("fresh-generation"));
            assert!(!fresh.contains("stale-generation"));
            assert!(!fresh.contains("different options"));
            for request in prior {
                let (status, reply) = request.join().unwrap();
                assert_eq!(status, OK);
                assert!(
                    String::from_utf8(reply.unwrap())
                        .unwrap()
                        .contains("stale-generation")
                );
            }
        });
        counts(w, 2, 0);
    });
}

#[path = "limits_test.rs"]
mod limits_test;
fn start<'scope, 'env: 'scope>(
    scope: &'scope thread::Scope<'scope, 'env>,
    app: &'scope Application,
    name: &'scope CStr,
    root: &'scope CStr,
) -> thread::ScopedJoinHandle<'scope, c_int> {
    let index = Index(app);
    scope.spawn(move || index.run(name, root))
}

#[path = "mutation_test.rs"]
mod mutation_test;
#[test]
fn quarantine() {
    run_isolated(Some(("CBM_INDEX_MAX_RESTARTS", "3")), |cache| {
        let root = TempDir::new();
        let w = Workers {
            recovery: Some(Recovery::default()),
            ..Workers::new(cache)
        };
        for _ in 0..2 {
            w.script.lock().unwrap().extend([
                Outcome::Crash,
                Outcome::Crash,
                Outcome::Crash,
                Outcome::Reply(w.reply.to_owned()),
            ]);
        }
        w.run(config(), |app| {
            for name in [c"recovery-one", c"recovery-two"] {
                assert_eq!(app.index(name, &path_text(&root.0)), 0);
            }
        });
        counts(&w, 8, 0);
        let files = w.recovery.unwrap().files.into_inner().unwrap();
        assert!(
            files[0].0.as_os_str().is_empty()
                && files[0].1.as_os_str().is_empty()
        );
        let logs = cache.join("logs");
        assert!(files[1].0.starts_with(&logs) && files[1].1.starts_with(&logs));
        assert_eq!(files[1].0, files[2].0);
        assert_eq!(files[2].0, files[3].0);
        assert_eq!(files[1].1, files[3].1);
        assert_ne!(files[1].0, files[1].1);
        assert_ne!(files[1].0, files[5].0);
        assert_ne!(files[1].1, files[5].1);
        for i in [1, 5] {
            assert!(files[i + 2].2.contains("crashing.c\tcrash\n"));
            assert!(!files[i].0.exists() && !files[i].1.exists());
        }
    });
}

#[test]
fn stop_retry() {
    fixture(false, &[], |w, app, root| {
        w.complete.store(true, Ordering::Release);
        w.hold_destroy.store(true, Ordering::Release);
        w.script.lock().unwrap().push_back(Outcome::Crash);
        let session = app.session(41, root);
        let request = index_frame(root);
        thread::scope(|scope| {
            let release = Release(w);
            let job = spawn(scope, &session, 2, &request);
            wait(|| w.destroys.load(Ordering::Acquire) == 1);
            session.cancel();
            drop(release);
            assert_eq!(job.join().unwrap(), (CANCELLED, None));
        });
        assert_eq!(w.count(), 1);
        assert_eq!(w.destroys.load(Ordering::Acquire), 1);
    });
}

#[path = "profile_test.rs"]
mod profile_test;

#[path = "race_test.rs"]
mod race_test;
