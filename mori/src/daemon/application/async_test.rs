use super::*;
use std::thread;
use std::time::{Duration, Instant};

const ASYNC: &str = r#","async":true"#;
const STATUS: &str = r#","status":true"#;

fn wait(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_millis(TIMEOUT.into());
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "application did not reach expected state"
        );
        thread::yield_now();
    }
}

struct Release<'a>(&'a Workers);
impl Drop for Release<'_> {
    fn drop(&mut self) {
        self.0.complete.store(true, Ordering::Release);
        self.0.hold_destroy.store(false, Ordering::Release);
    }
}

impl Workers {
    fn count(&self) -> usize {
        self.starts.lock().unwrap().len()
    }
    fn cancelled(&self) -> i32 {
        self.cancels.load(Ordering::Acquire)
    }
    fn drain(&self, app: &Application) {
        self.complete.store(true, Ordering::Release);
        wait(|| app.active() == 0);
    }
}
impl Application {
    fn active(&self) -> usize {
        // SAFETY: the application lives through the query.
        unsafe { cbm_daemon_application_active_jobs(self.handle) }
    }
    pub(super) fn session(&self, id: u64, root: &CStr) -> Session<'_> {
        let session = self.open(id);
        session.send(&context(root, Some(root)), OK);
        session
    }
}

fn fixture(
    permanent: bool,
    settings: &[(&CStr, &CStr)],
    run: impl FnOnce(&Workers, &Application, &CStr),
) {
    isolated(|cache| run_fixture(cache, permanent, settings, run));
}

fn run_fixture(
    cache: &std::path::Path,
    permanent: bool,
    settings: &[(&CStr, &CStr)],
    run: impl FnOnce(&Workers, &Application, &CStr),
) {
    let dir = TempDir::new();
    let settings =
        (!settings.is_empty()).then(|| Settings::new(cache, settings));
    let workers = Workers::new(cache);
    workers.complete.store(false, Ordering::Release);
    let mut cfg = config();
    if let Some(saved) = &settings {
        cfg.config = saved.0;
    }
    workers.run(cfg, |app| {
        // SAFETY: the handle is live and no sessions have opened.
        unsafe {
            cbm_daemon_application_set_permanent(app.handle, permanent);
        }
        let _release = Release(&workers);
        run(&workers, app, &path_text(&dir.0));
    });
}

struct Request<'a>(&'a Session<'a>);
// SAFETY: the runtime permits a request on a worker thread while the
// owner cancels it. The scoped borrow prevents close until it returns.
unsafe impl Send for Request<'_> {}
impl Request<'_> {
    fn call(self, token: u64, frame: &[u8]) -> (c_int, Option<Vec<u8>>) {
        self.0.tagged(token, frame)
    }
}

fn call(
    workers: &Workers,
    session: &Session<'_>,
    root: &CStr,
    extra: &str,
    token: u64,
    during: impl FnOnce(),
) -> (c_int, String) {
    let args = CString::new(format!(
        r#"{{"repo_path":"{}"{extra}}}"#,
        root.to_str().unwrap()
    ))
    .unwrap();
    let frame = wire::encode_tool(c"index_repository", &args).unwrap();
    thread::scope(|scope| {
        let request = Request(session);
        let job = scope.spawn(move || request.call(token, &frame));
        // Release the worker on timeout or assertion failure before joining.
        let release = Release(workers);
        during();
        wait(|| job.is_finished());
        std::mem::forget(release);
        let (status, bytes) = job.join().unwrap();
        (
            status,
            String::from_utf8(bytes.unwrap_or_default()).unwrap(),
        )
    })
}
fn now(
    workers: &Workers,
    session: &Session<'_>,
    root: &CStr,
    extra: &str,
) -> String {
    let (status, reply) = call(
        workers,
        session,
        root,
        extra,
        session.app.token.fetch_add(1, Ordering::Relaxed),
        || {},
    );
    assert_eq!(status, OK);
    reply
}
#[test]
fn status_polls() {
    fixture(true, &[], |w, app, root| {
        let session = app.session(7101, root);
        let started = now(w, &session, root, ASYNC);
        assert!(started.contains(r#""async":true"#));
        assert!(!started.contains(r#""isError":true"#));
        wait(|| w.count() == 1);
        assert!(now(w, &session, root, STATUS).contains(r#""state":"running""#));
        w.drain(app);
        let finished = now(w, &session, root, STATUS);
        assert!(finished.contains(r#""state":"succeeded""#));
        assert!(finished.contains(r#""finished_at""#));
        assert_eq!(w.cancelled(), 0);
        assert_eq!(w.count(), 1);
    });
}

#[test]
fn requester_close() {
    fixture(false, &[], |w, app, root| {
        let session = app.session(7201, root);
        let observer = app.session(7202, root);
        assert!(now(w, &session, root, ASYNC).contains(r#""async":true"#));
        wait(|| w.count() == 1);
        drop(session);
        assert_eq!(w.cancelled(), 0);
        assert_eq!(app.active(), 1);
        w.drain(app);
        assert!(
            now(w, &observer, root, STATUS).contains(r#""state":"succeeded""#)
        );
        assert_eq!(w.cancelled(), 0);
    });
}

#[test]
fn last_subscriber() {
    fixture(false, &[], |w, app, root| {
        let session = app.session(7301, root);
        let _observer = app.session(7302, root);
        let (status, _) = call(w, &session, root, "", 7303, || {
            wait(|| w.count() == 1);
            session.cancel();
            wait(|| w.cancelled() == 1);
        });
        assert_eq!(status, CANCELLED);
    });
}

#[test]
fn validation() {
    fixture(false, &[], |w, app, root| {
        let session = app.session(7401, root);
        for (extra, reason) in [
            (r#","async":true,"status":true"#, "exclusive"),
            (r#","async":"yes""#, "must be booleans"),
            (
                r#","async":true,"mode":"cross-repo-intelligence""#,
                "cross-repo-intelligence",
            ),
            (STATUS, "no index job or index is known"),
        ] {
            let reply = now(w, &session, root, extra);
            assert!(
                reply.contains(r#""isError":true"#) && reply.contains(reason),
                "{reply}"
            );
        }
        assert_eq!(w.count(), 0);
    });
}
#[test]
fn shutdown_hint() {
    fixture(false, &[], |w, app, root| {
        let session = app.session(7501, root);
        let (status, reply) = call(w, &session, root, "", 7502, || {
            wait(|| w.count() == 1);
            app.shutdown();
        });
        assert_eq!(status, OK);
        for part in ["cancelled", "async: true", "status: true"] {
            assert!(reply.contains(part), "{reply}");
        }
    });
}
#[test]
fn next_call_hint() {
    fixture(false, &[], |w, app, root| {
        let session = app.session(7601, root);
        call(w, &session, root, "", 7602, || {
            wait(|| w.count() == 1);
            session.cancel_request(7602);
        });
        wait(|| app.active() == 0);
        let status = now(w, &session, root, STATUS);
        for part in [r#""state":"cancelled""#, r#""notice""#, "async: true"] {
            assert!(status.contains(part), "{status}");
        }
        w.complete.store(true, Ordering::Release);
        let next = now(w, &session, root, "");
        for part in ["indexed", r#""notice""#, "cut short"] {
            assert!(next.contains(part), "{next}");
        }
        let after = now(w, &session, root, "");
        assert!(after.contains("indexed") && !after.contains(r#""notice""#));
    });
}

#[test]
fn auto_join() {
    fixture(
        true,
        &[(c"auto_index", c"true"), (c"auto_watch", c"false")],
        |w, app, root| {
            let automatic = app.session(7801, root);
            let init=automatic.text(wire::MCP,cr#"{"jsonrpc":"2.0","id":4100,"method":"initialize","params":{}}"#);
            assert!(init.contains(r#""result""#));
            wait(|| w.count() == 1);
            let args: serde_json::Value =
                serde_json::from_slice(w.starts.lock().unwrap()[0].as_bytes())
                    .unwrap();
            assert_eq!(args["_cbm_background"], true);
            let explicit = app.session(7802, root);
            let reply = now(w, &explicit, root, ASYNC);
            assert!(!reply.contains("different options"));
            assert!(!reply.contains(r#""isError":true"#));
            assert!(reply.contains(r#""joined":true"#));
            assert_eq!(w.count(), 1);
            assert_eq!(app.active(), 1);
            drop(explicit);
            automatic.cancel();
        },
    );
}

#[test]
fn lone_client() {
    fixture(false, &[], |w, app, root| {
        let session = app.session(7701, root);
        let refused = now(w, &session, root, ASYNC);
        assert!(
            refused.contains(r#""isError":true"#)
                && refused.contains("daemon start")
        );
        assert_eq!(w.count(), 0);
        assert!(!now(w, &session, root, STATUS).contains("daemon start"));
        let message=CString::new(format!(r#"{{"jsonrpc":"2.0","id":7702,"method":"tools/call","params":{{"name":"index_repository","arguments":{{"repo_path":"{}","async":true}}}}}}"#,root.to_str().unwrap())).unwrap();
        let reply = session.text(wire::MCP, &message);
        assert!(
            reply.contains(r#"\"async\":true"#)
                && !reply.contains("daemon start")
        );
        wait(|| w.count() == 1);
        assert_eq!(w.cancelled(), 0);
        w.drain(app);
    });
}

fn owner_poll(
    w: &Workers,
    app: &Application,
    root: &CStr,
    id: u64,
    expected: &str,
) {
    let session = app.session(id, root);
    let field = format!(r#""project":"{expected}""#);
    let started = now(w, &session, root, ASYNC);
    assert!(started.contains(&field) && !started.contains(r#""isError":true"#));
    assert!(!started.contains(r#""project":"twin-2134s""#));
    wait(|| w.count() == 1);
    let running = now(w, &session, root, STATUS);
    assert!(
        running.contains(&field) && running.contains(r#""state":"running""#)
    );
    assert!(!running.contains(r#""isError":true"#));
    w.drain(app);
    let finished = now(w, &session, root, STATUS);
    assert!(
        finished.contains(&field) && finished.contains(r#""state":"succeeded""#)
    );
    assert_eq!(w.cancelled(), 0);
}

fn seed(root: &CStr, name: &str) {
    let cache =
        std::path::PathBuf::from(std::env::var_os("CBM_CACHE_DIR").unwrap());
    let canonical = std::fs::canonicalize(root.to_str().unwrap()).unwrap();
    watch_test::seed_project(&cache, &path_text(&canonical), name);
}

#[test]
fn root_owner() {
    fixture(true, &[], |w, app, root| {
        seed(root, "owned-2134s");
        owner_poll(w, app, root, 7801, "owned-2134s");
    });
}

#[test]
fn derived_key() {
    isolated(|cache| {
        run_fixture(cache, true, &[], |w, app, root| {
            owner_poll(w, app, root, 7811, &project(root));
        });
        run_fixture(cache, true, &[], |w, app, root| {
            let name = project(root);
            seed(root, &name);
            seed(root, "twin-2134s");
            owner_poll(w, app, root, 7812, &name);
        });
    });
}

#[test]
fn ambiguous_root() {
    fixture(true, &[], |w, app, root| {
        seed(root, "first-2134s");
        seed(root, "second-2134s");
        let session = app.session(7821, root);
        for mode in [ASYNC, STATUS] {
            let reply = now(w, &session, root, mode);
            for field in [
                r#""isError":true"#,
                "several indexed projects share root_path",
                "first-2134s",
                "second-2134s",
            ] {
                assert!(reply.contains(field), "{reply}");
            }
        }
        assert_eq!(w.count(), 0);
    });
}

unsafe extern "C" {
    fn cbm_daemon_application_hold_job_before_start_for_test(hold: bool);
}

struct Held;
impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: only this process's job can be held.
        unsafe {
            cbm_daemon_application_hold_job_before_start_for_test(false);
        }
    }
}

fn exact(reply: String, error: bool, text: &str) {
    let mut bytes = reply.into_bytes();
    let shape = b"dddd-dd-ddTdd:dd:ddZ";
    for i in 0..bytes.len().saturating_sub(shape.len() - 1) {
        let part = &mut bytes[i..i + shape.len()];
        if part.iter().zip(shape).all(|(actual, expected)| {
            if *expected == b'd' {
                actual.is_ascii_digit()
            } else {
                actual == expected
            }
        }) {
            part.copy_from_slice(shape);
        }
    }
    let quoted = serde_json::to_string(text).unwrap();
    let structured = if error {
        format!(r#"{{"error":{quoted}}}"#)
    } else {
        text.to_string()
    };
    let expected = format!(
        r#"{{"content":[{{"type":"text","text":{quoted}}}],"structuredContent":{structured},"isError":{error}}}"#
    );
    assert_eq!(String::from_utf8(bytes).unwrap(), expected);
}

#[test]
fn exact_replies() {
    fixture(true, &[], |w, app, root| {
        let session = app.session(7901, root);
        let name = project(root);
        let ask = |extra| now(w, &session, root, extra);
        exact(
            ask(STATUS),
            true,
            &format!(
                "no index job or index is known for project '{name}'; start one with index_repository(repo_path=..., async: true)"
            ),
        );
        // SAFETY: this isolated application has no other active jobs.
        unsafe {
            cbm_daemon_application_hold_job_before_start_for_test(true);
        }
        let held = Held;
        let time = "dddd-dd-ddTdd:dd:ddZ";
        exact(
            ask(ASYNC),
            false,
            &format!(
                r#"{{"project":"{name}","state":"queued","async":true,"joined":false,"poll":"call index_repository with the same repo_path and status: true until state is succeeded, failed or cancelled"}}"#
            ),
        );
        exact(
            ask(STATUS),
            false,
            &format!(
                r#"{{"project":"{name}","state":"queued","async":true,"started_at":"{time}","poll":"call again with status: true until state is succeeded, failed or cancelled"}}"#
            ),
        );
        exact(
            ask(r#","async":true,"mode":"fast""#),
            true,
            "another index operation for this project is active with different options",
        );
        drop(held);
        wait(|| w.count() == 1);
        w.drain(app);
        exact(
            ask(STATUS),
            false,
            &format!(
                r#"{{"project":"{name}","state":"succeeded","async":true,"started_at":"{time}","finished_at":"{time}"}}"#
            ),
        );
        let prefix = "x".repeat(510);
        let failure=CString::new(format!(r#"{{"content":[{{"type":"text","text":"{prefix}étail"}}],"isError":true}}"#)).unwrap();
        w.script.lock().unwrap().extend([
            Outcome::Reply(failure),
            Outcome::Crash,
            Outcome::Crash,
        ]);
        ask(ASYNC);
        w.drain(app);
        exact(
            ask(STATUS),
            false,
            &format!(
                r#"{{"project":"{name}","state":"failed","async":true,"started_at":"{time}","finished_at":"{time}","error":"{prefix}"}}"#
            ),
        );
        exact(
            ask(""),
            true,
            &format!(
                "index worker ended with crash (exit=-1, signal=0); inspect log: {}",
                w.log.to_str().unwrap()
            ),
        );
    });
}

#[path = "admission_test.rs"]
mod admission_test;

#[path = "subscriber_test.rs"]
mod subscriber_test;
// The index callback accepts a concurrent programmatic request. The
// scoped thread must finish before the application is freed.
struct Index<'a>(&'a Application);
unsafe impl Send for Index<'_> {}
impl Index<'_> {
    fn run(self, name: &CStr, root: &CStr) -> c_int {
        self.0.index(name, root)
    }
}
