use super::*;

unsafe extern "C" {
    fn cbm_daemon_application_index(
        app: Handle,
        project: *const c_char,
        root: *const c_char,
    ) -> c_int;
}

struct Workers {
    recovery: Option<Recovery>,
    lock_manager: Handle,
    attempts: AtomicI32,
    acquired: AtomicI32,
    fail_busy: bool,
    script: Mutex<std::collections::VecDeque<Outcome>>,
    budgets: Mutex<Vec<usize>>,
    starts: Mutex<Vec<CString>>,
    destroys: AtomicI32,
    cancels: AtomicI32,
    complete: AtomicBool,
    hold_destroy: AtomicBool,
    unsafe_clean: bool,
    reply: &'static CStr,
    log: CString,
}

impl Workers {
    fn new(cache: &std::path::Path) -> Self {
        let reply = cr#"{"content":[{"type":"text","text":"{\"status\":\"indexed\"}"}]}"#;
        Self {
            script: Mutex::default(),
            budgets: Mutex::default(),
            lock_manager: ptr::null_mut(),
            attempts: AtomicI32::new(0),
            acquired: AtomicI32::new(0),
            fail_busy: false,
            recovery: None,
            starts: Mutex::default(),
            destroys: AtomicI32::new(0),
            cancels: AtomicI32::new(0),
            complete: AtomicBool::new(true),
            hold_destroy: AtomicBool::new(false),
            unsafe_clean: false,
            reply,
            log: path_text(&cache.join("cbm-fake-worker.log")),
        }
    }
    fn run(&self, mut cfg: AppConfig, test: impl FnOnce(&Application)) {
        let ops = WorkerOps {
            context: ptr::from_ref(self).cast_mut().cast(),
            start: Some(start),
            poll: Some(poll),
            cancel: Some(cancel),
            log_path: Some(log_path),
            destroy: Some(destroy),
        };
        cfg.worker_ops = &ops;
        // SAFETY: all worker calls finish before the application releases
        // the borrowed callback table and context.
        let app = unsafe { Application::configured(&cfg) };
        test(&app);
        app.shutdown();
    }
}

enum Outcome {
    DurationLimit,
    Silent,
    Reply(CString),
    Crash,
}

struct Worker {
    project: Option<CString>,
    lease: Option<Lease>,
    outcome: Option<Outcome>,
    cancelled: bool,
    result: WorkerResult,
}

// A single job thread owns each worker between start and destroy. Results
// and log names are borrowed only until that thread copies them.
unsafe extern "C" fn start(
    ctx: Handle,
    args: *const c_char,
    budget: usize,
    marker: *const c_char,
    quarantine: *const c_char,
    _origin: u64,
    out: *mut Handle,
) -> c_int {
    // SAFETY: run lends the context, the job lends args and an output slot.
    unsafe {
        let workers = &*ctx.cast::<Workers>();
        let key = if workers.lock_manager.is_null() {
            None
        } else {
            let args: serde_json::Value =
                serde_json::from_slice(CStr::from_ptr(args).to_bytes()).unwrap();
            let name = args["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| args["repo_path"].as_str())
                .unwrap();
            Some(CString::new(project(&CString::new(name).unwrap())).unwrap())
        };
        if let Some(capture) = &workers.recovery
            && capture.capture(borrow(marker), borrow(quarantine)).is_err()
        {
            return -1;
        }
        workers.budgets.lock().unwrap().push(budget);
        workers
            .starts
            .lock()
            .unwrap()
            .push(CStr::from_ptr(args).to_owned());
        *out = Box::into_raw(Box::new(Worker {
            cancelled: false,
            project: key,
            lease: None,
            outcome: workers.script.lock().unwrap().pop_front(),
            result: WorkerResult::cancelled(),
        }))
        .cast();
    }
    0
}

unsafe extern "C" fn poll(
    ctx: Handle,
    handle: Handle,
    out: *mut *const WorkerResult,
) -> c_int {
    // SAFETY: the job polls a live worker with an exclusive output slot.
    unsafe {
        let workers = &*ctx.cast::<Workers>();
        let worker = &mut *handle.cast::<Worker>();
        *out = null();
        if !worker.cancelled {
            if let Some(name) = &worker.project
                && worker.lease.is_none()
            {
                workers.attempts.fetch_add(1, Ordering::Release);
                match Lease::acquire(workers.lock_manager, name, None) {
                    Ok(lease) => {
                        worker.lease = Some(lease);
                        workers.acquired.fetch_add(1, Ordering::Release);
                    }
                    Err(LeaseError::Busy) if !workers.fail_busy => return 0,
                    Err(_) => return -1,
                }
            }
            if !workers.complete.load(Ordering::Acquire) {
                return 0;
            }
            worker.result.outcome = 0;
            worker.result.exit_code = 0;
            worker.result.cancellation_requested = false;
            worker.result.tree_quiesced = !workers.unsafe_clean;
            worker.result.supervision_failed = workers.unsafe_clean;
            match &worker.outcome {
                None => {
                    worker.result.response = workers.reply.as_ptr().cast_mut()
                }
                Some(Outcome::Reply(reply)) => {
                    worker.result.response = reply.as_ptr().cast_mut()
                }
                Some(Outcome::Silent) => {
                    worker.result.response_missing = true;
                    for (slot, byte) in worker
                        .result
                        .last_phase
                        .iter_mut()
                        .zip(b"incremental.purge.progress")
                    {
                        *slot = c_char::from_ne_bytes([*byte]);
                    }
                }
                Some(Outcome::DurationLimit) => {
                    worker.result.outcome = 4;
                    worker.result.exit_code = -1;
                    worker.result.violation = Violation {
                        resource: 4,
                        observed: 7001,
                        limit: 7000,
                    };
                }
                Some(Outcome::Crash) => {
                    worker.result.outcome = OUTCOME_CRASH;
                    worker.result.exit_code = -1;
                }
            }
        }
        *out = &worker.result;
    }
    1
}
unsafe extern "C" fn cancel(ctx: Handle, handle: Handle) -> bool {
    // SAFETY: only the owning job cancels this worker.
    unsafe {
        let worker = &mut *handle.cast::<Worker>();
        if !worker.cancelled {
            worker.cancelled = true;
            (*ctx.cast::<Workers>())
                .cancels
                .fetch_add(1, Ordering::Release);
        }
    }
    true
}
unsafe extern "C" fn log_path(ctx: Handle, _: Handle) -> *const c_char {
    // SAFETY: run retains the log name through destroy.
    unsafe { (*ctx.cast::<Workers>()).log.as_ptr() }
}
unsafe extern "C" fn destroy(ctx: Handle, handle: Handle) {
    // SAFETY: balance the one allocation in start. The result borrows static or worker-owned bytes.
    unsafe {
        (*ctx.cast::<Workers>())
            .destroys
            .fetch_add(1, Ordering::Release);
        let deadline = std::time::Instant::now()
            + std::time::Duration::from_millis(TIMEOUT.into());
        while (*ctx.cast::<Workers>())
            .hold_destroy
            .load(Ordering::Acquire)
            && std::time::Instant::now() < deadline
        {
            std::thread::yield_now();
        }
        let worker = Box::from_raw(handle.cast::<Worker>());
        if let Some(lease) = worker.lease {
            lease.release();
        }
    }
}

impl Application {
    fn index(&self, name: &CStr, root: &CStr) -> c_int {
        // SAFETY: the application and both strings stay live for the call.
        unsafe {
            cbm_daemon_application_index(
                self.handle.cast(),
                name.as_ptr(),
                root.as_ptr(),
            )
        }
    }
}

#[test]
fn tool_errors() {
    isolated(|cache| {
        let replies=[
            cr#"{"content":[{"type":"text","text":"indexed"}],"isError":false}"#,
            cr#"{"content":[{"type":"text","text":"aborted_previous_preserved"}],"isError":true}"#,
            cr#"{"content":[{"type":"text","text":"persist_failed"}],"isError":true}"#,
            cr#"{"error":"malformed worker response"}"#,
        ];
        for (i, reply) in replies.into_iter().enumerate() {
            let workers = Workers {
                reply,
                ..Workers::new(cache)
            };
            workers.run(config(), |app| {
                let result = app.index(c"tool-error-fixture", &path_text(cache));
                if i == 0 {
                    assert_eq!(result, 0);
                } else {
                    assert!(result < 0);
                }
            });
            assert_eq!(workers.starts.lock().unwrap().len(), 1);
            assert_eq!(workers.destroys.load(Ordering::Acquire), 1);
        }
    });
}
#[test]
fn uncontained_tree() {
    isolated(|cache| {
        let workers = Workers {
            unsafe_clean: true,
            ..Workers::new(cache)
        };
        workers.run(config(), |app| {
            assert!(app.index(c"unsafe-clean-project", &path_text(cache)) < 0);
        });
        assert_eq!(workers.starts.lock().unwrap().len(), 1);
        assert_eq!(workers.destroys.load(Ordering::Acquire), 1);
    });
}

unsafe extern "C" {
    fn cbm_config_set(
        config: Handle,
        key: *const c_char,
        value: *const c_char,
    ) -> c_int;
}

struct Settings(*mut Config);
impl Drop for Settings {
    fn drop(&mut self) {
        // SAFETY: the application released this config before drop.
        unsafe {
            cbm_config_close(self.0);
        }
    }
}
impl Settings {
    fn new(cache: &std::path::Path, values: &[(&CStr, &CStr)]) -> Self {
        // SAFETY: open copies the path and each setter copies its arguments.
        unsafe {
            let raw = cbm_config_open(path_text(cache).as_ptr());
            assert!(!raw.is_null());
            let settings = Self(raw);
            for (key, value) in values {
                assert_eq!(
                    cbm_config_set(raw.cast(), key.as_ptr(), value.as_ptr()),
                    0
                );
            }
            settings
        }
    }
}

fn arguments(name: &CStr, root: &CStr, values: &[(&CStr, &CStr)]) -> String {
    let dir = TempDir::new();
    let settings = Settings::new(&dir.0, values);
    let workers = Workers::new(&dir.0);
    workers.run(
        AppConfig {
            config: settings.0,
            ..config()
        },
        |app| {
            assert_eq!(app.index(name, root), 0);
        },
    );
    workers
        .starts
        .into_inner()
        .unwrap()
        .remove(0)
        .into_string()
        .unwrap()
}

#[test]
fn resource_policy() {
    isolated(|_| {
        let root = TempDir::new();
        let args = arguments(
            c"policy-programmatic",
            &path_text(&root.0),
            &[
                (c"index_max_files", c"5"),
                (c"index_max_source_mb", c"6"),
                (c"index_max_rss_mb", c"64"),
                (c"index_max_duration_seconds", c"7"),
            ],
        );
        let args: serde_json::Value = serde_json::from_str(&args).unwrap();
        let policy = &args["_cbm_index_policy"];
        assert_eq!(policy["index_max_files"], "5");
        assert_eq!(policy["index_max_source_mb"], "6");
        assert_eq!(policy["index_max_rss_mb"], "64");
        assert_eq!(policy["index_max_duration_seconds"], "7");
    });
}

#[test]
fn doc_candidates() {
    isolated(|_| {
        for (setting, expected) in [
            (None, None),
            (Some(c"false"), Some(false)),
            (Some(c"on"), Some(true)),
            (Some(c"maybe"), None),
        ] {
            let root = TempDir::new();
            let values = setting.map(|value| (c"doc_candidates", value));
            let args = arguments(
                c"doccand-programmatic",
                &path_text(&root.0),
                values.as_slice(),
            );
            let args: serde_json::Value = serde_json::from_str(&args).unwrap();
            assert!(args.is_object());
            assert_eq!(
                args.get("doc_candidates").map(|v| v.as_bool().unwrap()),
                expected
            );
        }
    });
}

#[test]
fn worker_json() {
    use std::os::unix::fs::DirBuilderExt;
    isolated(|_| {
        let root = TempDir::new();
        let odd = root.0.join("q\"\x1fé");
        std::fs::DirBuilder::new().mode(0o700).create(&odd).unwrap();
        let args = arguments(
            c"custom",
            &path_text(&odd),
            &[(c"doc_candidates", c"true"), (c"index_max_files", c"5")],
        );
        let expected = format!(
            r#"{{"repo_path":"{}/q\"\u001Fé","doc_candidates":true,"_cbm_index_policy":{{"index_max_files":"5","index_max_source_mb":"off","index_max_rss_mb":"off","index_max_duration_seconds":"off"}},"_cbm_background":true,"name":"custom"}}"#,
            root.0.display()
        );
        assert_eq!(args, expected);
    });
}

#[path = "async_test.rs"]
mod async_test;

fn failed_worker(
    id: u64,
    outcome: Outcome,
    extra: &str,
    check: impl FnOnce(&str, &CStr),
) {
    isolated(|cache| {
        let dir = TempDir::new();
        let root = path_text(&dir.0);
        let workers = Workers::new(cache);
        let has_policy = matches!(outcome, Outcome::DurationLimit);
        workers.script.lock().unwrap().push_back(outcome);
        let settings = has_policy.then(|| Settings::new(cache, &[]));
        let mut cfg = config();
        if let Some(saved) = &settings {
            cfg.config = saved.0;
        }
        workers.run(cfg, |app| {
            let session = app.session(id, &root);
            let args = CString::new(format!(
                r#"{{"repo_path":"{}"{extra}}}"#,
                root.to_str().unwrap()
            ))
            .unwrap();
            let request = wire::encode_tool(c"index_repository", &args).unwrap();
            let reply = session.send(&request, OK).unwrap();
            check(std::str::from_utf8(&reply).unwrap(), &workers.log);
        });
        assert_eq!(workers.starts.lock().unwrap().len(), 1);
        assert_eq!(workers.destroys.load(Ordering::Acquire), 1);
    });
}

#[test]
fn duration_limit() {
    failed_worker(
        4188,
        Outcome::DurationLimit,
        r#","name":"DaemonWorkerResourceFixture""#,
        |reply, _| {
            for part in [
                "resource_limit_exceeded",
                r#"\"stage\":\"worker\""#,
                r#"\"resource\":\"duration_ms\""#,
                r#"\"observed\":7001"#,
                r#"\"limit\":7000"#,
                r#"\"unit\":\"milliseconds\""#,
            ] {
                assert!(reply.contains(part), "{reply}");
            }
        },
    );
}

#[test]
fn missing_reply() {
    failed_worker(1300, Outcome::Silent, "", |reply, log| {
        assert!(reply.contains("without writing a response"));
        assert!(reply.contains("incremental.purge.progress"));
        assert!(reply.contains(log.to_str().unwrap()));
        assert!(!reply.contains("indexed"));
    });
}

#[test]
fn over_budget() {
    let response=cr#"{"content":[{"type":"text","text":"{\"project\":\"budget\",\"status\":\"error\",\"reason\":\"over_memory_budget\",\"previous_index\":\"preserved\"}"}],"isError":true}"#;
    failed_worker(71, Outcome::Reply(response.to_owned()), "", |reply, _| {
        assert!(reply.contains("over_memory_budget"));
        assert!(reply.contains(r#""isError":true"#));
    });
}
use std::{fs, io::Write, path::PathBuf};

#[derive(Default)]
struct Recovery {
    files: Mutex<Vec<(PathBuf, PathBuf, String)>>,
}

impl Recovery {
    fn capture(
        &self,
        marker: Option<&CStr>,
        quarantine: Option<&CStr>,
    ) -> std::io::Result<()> {
        let path = |name: Option<&CStr>| {
            PathBuf::from(name.unwrap_or_default().to_str().unwrap())
        };
        let marker = path(marker);
        let quarantine = path(quarantine);
        let seen = fs::read_to_string(&quarantine).unwrap_or_default();
        let mut attempts = self.files.lock().unwrap();
        if matches!(attempts.len(), 1 | 2 | 5 | 6) {
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&marker)?;
            file.write_all(b"S crashing.c\n")?;
        }
        attempts.push((marker, quarantine, seen));
        Ok(())
    }
}
