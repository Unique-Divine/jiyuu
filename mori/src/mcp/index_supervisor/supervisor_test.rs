use super::*;
#[cfg(unix)]
use crate::daemon_test::TempDir;
#[cfg(windows)]
use crate::mcp_test::TempDir;
use arguments::{BUDGET, BUILD, FENCE, MARKER, QUARANTINE, SINGLE};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::AtomicU64;
use std::{
    fs,
    io::Write,
    path::Path,
    thread,
    time::{Duration, Instant},
};

unsafe extern "C" {
    fn cbm_daemon_process_role(argc: i32, argv: *const *mut c_char) -> i32;
    fn cbm_mem_init_with_cap(fraction: f64, cap: usize);
    fn cbm_mem_budget() -> usize;
    fn cbm_log_init_for_process(quiet: bool, worker: bool);
    fn cbm_log_set_level(level: i32);
    fn cbm_log_set_format(format: i32);
    fn cbm_log_set_sink_ex(sink: Option<unsafe extern "C" fn(Text)>, mode: i32);
    fn cbm_mcp_supervised_result_disposition(
        status: i32,
        result: *const WorkerResult,
    ) -> i32;
    fn cbm_progress_sink_init(file: *mut libc::FILE);
    fn cbm_progress_sink_fn(line: Text);
    fn cbm_progress_sink_fini();
    #[cfg(windows)]
    fn __acrt_iob_func(index: u32) -> *mut libc::FILE;
    #[cfg(unix)]
    #[cfg_attr(target_os = "macos", link_name = "__stderrp")]
    static mut stderr: *mut libc::FILE;
    #[link_name = "cbm_profile_active"]
    static mut PROFILE: bool;
}

fn parse(args: &[&CStr], status: i32, role: Option<i32>) -> Invocation {
    let argv = args.iter().map(|s| s.as_ptr()).collect::<Vec<_>>();
    let mut invocation = Invocation::default();
    // SAFETY: argv points to live terminated strings and the output is writable.
    unsafe {
        assert_eq!(
            cbm_index_worker_parse_process_argv(
                argv.len() as i32,
                argv.as_ptr(),
                &mut invocation
            ),
            status
        );
        if let Some(expected) = role {
            assert_eq!(
                cbm_daemon_process_role(argv.len() as i32, argv.as_ptr().cast()),
                expected
            );
        }
    }
    invocation
}

#[test]
fn grammar() {
    assert!(cbm_index_supervisor_capture_build_fingerprint());
    let build = build();
    assert_eq!(build.count_bytes(), 64);
    let mut other = build.as_bytes().to_vec();
    other[0] = if other[0] == b'0' { b'1' } else { b'0' };
    let other = CString::new(other).unwrap();
    let mut base = vec![
        c"test-runner",
        c"cli",
        c"--index-worker",
        BUILD,
        &build,
        c"index_repository",
        cr#"{"__cbm_test_worker":"hang-tree"}"#,
        c"--response-out",
        c"/tmp/r",
    ];
    let full = [
        &base[..],
        &[
            BUDGET, c"1024", SINGLE, MARKER, c"/tmp/m", QUARANTINE, c"/tmp/q",
            FENCE, c"/tmp/f",
        ],
    ]
    .concat();
    let inv = parse(&full, 1, Some(3));
    assert!(inv.single);
    assert_eq!(inv.budget, 1024);
    for (field, index) in [
        (inv.args, 6),
        (inv.response, 8),
        (inv.marker, 13),
        (inv.quarantine, 15),
        (inv.fence, 17),
    ] {
        // SAFETY: the parsed fields borrow the full vector above.
        assert_eq!(unsafe { optional(field) }, Some(full[index]));
    }
    assert!(parse(&full[..16], 1, Some(3)).fence.is_null());
    parse(&[&base[..], &full[11..16]].concat(), 1, Some(3));
    base[6] = c"{}";
    for (tail, role) in [
        (&[FENCE, c"/tmp/f", QUARANTINE, c"/tmp/q"][..], Some(0)),
        (&[FENCE, c""], Some(0)),
        (&[QUARANTINE, c"/tmp/q", MARKER, c"/tmp/m"], None),
        (&[c"unexpected"], None),
        (&[BUDGET, c"0"], Some(0)),
        (&[BUDGET, c"184467440737095516160"], Some(0)),
    ] {
        parse(&[&base[..], tail].concat(), 2, role);
    }
    parse(&[&base[..3], &base[5..]].concat(), 2, Some(0));
    base[4] = &other;
    parse(&base, 4, None);
    parse(
        &[
            c"test-runner",
            c"cli",
            c"search_code",
            c"--query",
            c"--index-worker",
        ],
        2,
        Some(0),
    );
}

#[test]
fn memory_floor() {
    let m = 1024 * 1024;
    let half = usize::MAX / 2;
    for (value, expected) in [
        (0, 0),
        (4096, 0),
        (8192, 0),
        (512 * m - 1, 0),
        (512 * m, 768 * m),
        (512 * m + 1, 768 * m + 1),
        (1024 * m, 1536 * m),
        (half, half + half / 2),
        (usize::MAX - 1, usize::MAX),
        (usize::MAX, usize::MAX),
    ] {
        assert_eq!(cbm_index_worker_job_memory_limit(value), expected);
    }
}

// libtest selects this child by exact name. Everything after "--" is the
// supervisor's original worker command, including the executable path.
#[test]
#[ignore = "invoked by the supervisor"]
fn probe() {
    #[cfg(windows)]
    if std::env::var_os("MORI_TEST_DESCENDANT").is_some() {
        loop {
            thread::park();
        }
    }
    let args = std::env::args()
        .skip_while(|a| a != "--")
        .skip(1)
        .map(|a| CString::new(a).unwrap())
        .collect::<Vec<_>>();
    assert!(cbm_index_supervisor_capture_build_fingerprint());
    let inv = parse(
        &args.iter().map(|a| a.as_c_str()).collect::<Vec<_>>(),
        1,
        None,
    );
    // SAFETY: the parsed invocation borrows args until this child exits.
    let json: serde_json::Value = unsafe {
        serde_json::from_slice(CStr::from_ptr(inv.args).to_bytes()).unwrap()
    };
    let mode = json["__cbm_test_worker"].as_str().unwrap_or("index");
    let repo = CString::new(json["repo_path"].as_str().unwrap_or("")).unwrap();
    let mut buffer = [0; 4096];
    // SAFETY: this isolated child owns its stderr and all role arguments. It
    // exits without returning from this function while the buffer is live.
    unsafe {
        if mode == "index" {
            unsafe extern "C" {
                fn cbm_alloc_init();
            }
            cbm_alloc_init();
        }
        if mode == "buffered-kill" {
            assert_eq!(
                libc::setvbuf(
                    #[cfg(unix)]
                    stderr,
                    #[cfg(windows)]
                    __acrt_iob_func(2),
                    buffer.as_mut_ptr(),
                    libc::_IOFBF,
                    buffer.len()
                ),
                0
            );
        }
        cbm_index_worker_log_begin(inv.args, repo.as_ptr());
        cbm_index_set_worker_role_options(
            true,
            inv.response,
            inv.single,
            inv.marker,
            inv.quarantine,
            inv.budget,
        );
        cbm_index_set_worker_publish_fence(inv.fence);
        cbm_mem_init_with_cap(0.5, inv.budget);
        cbm_log_init_for_process(false, true);
    }
    let response = Path::new(args[8].to_str().unwrap());
    match mode {
        #[cfg(unix)]
        "index" => crate::mcp_test::run_worker(inv.args, response),
        "hang-tree" => hang(),
        "clean" | "heartbeat" => {
            fs::write(response,format!(r#"{{"content":[{{"type":"text","text":"{mode}"}}],"isError":false}}"#)).unwrap();
            if mode == "heartbeat" {
                log!(1, c"pipeline.discover", c"files", c"1");
                eprintln!("async worker heartbeat probe ready");
            } else {
                eprintln!("async worker clean probe pid={}", std::process::id());
            }
        }
        "silent-exit" => {
            log!(1, c"incremental.edge_snapshot", c"captured", c"3");
            eprintln!("async worker silent-exit probe");
        }
        "crash" => {
            eprintln!("async worker crash probe");
            std::process::abort();
        }
        "buffered-kill" => {
            log!(
                1,
                c"index.worker.buffered_kill_probe",
                c"phase",
                c"before_kill"
            );
            // SAFETY: terminate only this probe without flushing stderr.
            unsafe {
                #[cfg(unix)]
                libc::raise(libc::SIGKILL);
                #[cfg(windows)]
                libc::_exit(1);
            }
            #[cfg(unix)]
            unreachable!()
        }
        "truncated" => {
            fs::write(response, br#"{"content":["#).unwrap();
            eprintln!("truncated worker reply probe");
        }
        "oversize" => {
            fs::File::create(response)
                .unwrap()
                .set_len(10 * 1024 * 1024 - 15)
                .unwrap();
            eprintln!("async worker oversized response probe");
        }
        _ => panic!("unexpected probe"),
    }
    // SAFETY: the probe has finished writing its files and log.
    unsafe {
        libc::fflush(null_mut());
        libc::_exit(0);
    }
}

fn hang() -> ! {
    // SAFETY: this isolated probe ignores termination. Its descendant calls
    // only pause after fork and is reaped by process tree supervision.
    #[cfg(unix)]
    let pid = unsafe {
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
        let pid = libc::fork();
        if pid == 0 {
            loop {
                libc::pause();
            }
        }
        pid
    };
    #[cfg(windows)]
    let pid = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "index_supervision::worker::role::supervisor_test::probe",
        ])
        .env("MORI_TEST_DESCENDANT", "1")
        .spawn()
        .unwrap()
        .id();
    assert!(pid > 0);
    // Before the marker: a test appends to this log once the marker is there, and
    // this process would write over that line.
    eprintln!("async worker hang-tree probe");
    if let Ok(marker) = std::env::var("CBM_INDEX_MARKER_FILE") {
        let single =
            std::env::var("CBM_INDEX_SINGLE_THREAD").unwrap_or_default();
        let quarantine =
            std::env::var("CBM_INDEX_QUARANTINE_FILE").unwrap_or_default();
        // SAFETY: the worker role owns the fence string and has initialized memory accounting.
        let (budget, fence) = unsafe {
            (
                cbm_mem_budget(),
                optional(cbm_index_worker_publish_fence())
                    .unwrap_or(c"")
                    .to_string_lossy(),
            )
        };
        fs::write(&marker,format!("single={single}\nmarker={marker}\nquarantine={quarantine}\nbudget={budget}\ndescendant={pid}\nfence={fence}\n")).unwrap();
    }
    loop {
        thread::park();
    }
}

static EVENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
unsafe extern "C" fn event(line: Text) {
    // SAFETY: the logger lends a terminated line for this call.
    if let Some(text) = unsafe { optional(line) } {
        EVENTS
            .lock()
            .unwrap()
            .push(text.to_string_lossy().into_owned());
    }
}

fn isolated(run: impl FnOnce(&Path)) {
    if let Some(cache) = std::env::var_os("SUPERVISOR_TEST_CACHE") {
        assert!(cbm_index_supervisor_capture_build_fingerprint());
        // SAFETY: each child owns its process-wide log sink until exit.
        unsafe {
            cbm_log_set_level(1);
            cbm_log_set_format(0);
            cbm_log_set_sink_ex(Some(event), 1);
        }
        run(cache.as_ref());
        return;
    }
    let dir = TempDir::new();
    let name = thread::current().name().unwrap().to_owned();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", &name, "--nocapture"])
        .current_dir(&dir.0)
        .env_clear()
        .env("HOME", &dir.0)
        .env("SUPERVISOR_TEST_CACHE", &dir.0)
        .env("CBM_CACHE_DIR", &dir.0);
    if name.ends_with("quiet_timeout") {
        child.env("CBM_INDEX_WORKER_TIMEOUT_S", "1");
    }
    if name.ends_with("async_jobs") {
        child
            .env("CBM_INDEX_SINGLE_THREAD", "parent-single")
            .env("CBM_INDEX_MARKER_FILE", "parent-marker")
            .env("CBM_INDEX_QUARANTINE_FILE", "parent-quarantine");
    }
    assert!(child.status().unwrap().success());
}

fn options() -> Start<'static> {
    Start {
        budget: 0,
        policy: Policy::default(),
        single: false,
        marker: None,
        quarantine: None,
        callback: None,
        context: null_mut(),
        origin: 0,
    }
}
fn start(mode: &str, opts: Start<'_>) -> Box<Worker> {
    let mut json = serde_json::json!({"__cbm_test_worker":mode});
    if mode == "buffered-kill" {
        json["repo_path"] = serde_json::json!(
            std::env::current_dir().unwrap().join("some repo")
        );
    }
    Worker::start(&CString::new(json.to_string()).unwrap(), opts).unwrap()
}
fn path(s: &CStr) -> &Path {
    Path::new(s.to_str().unwrap())
}
fn wait(seconds: u64, mut check: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(seconds);
    while !check() {
        assert!(Instant::now() < end, "worker missed deadline");
        thread::yield_now();
    }
}
fn terminal(w: &Worker) -> &WorkerResult {
    let mut result = None;
    wait(90, || {
        result = w.poll().unwrap();
        result.is_some()
    });
    result.unwrap()
}
fn logged(w: &Worker, needle: &str) {
    wait(60, || {
        fs::read_to_string(path(&w.files.log)).is_ok_and(|s| s.contains(needle))
    });
}
#[test]
fn sync_cancel() {
    isolated(|_| {
        let cancel = AtomicI32::new(1);
        let mut result = WorkerResult::default();
        // SAFETY: the cancel flag and output live through the synchronous call.
        let status = unsafe {
            native::cbm_index_spawn_worker_with_policy_log_cancel(
                cr#"{"__cbm_test_worker":"hang-tree"}"#.as_ptr(),
                None,
                false,
                null(),
                null(),
                None,
                null_mut(),
                Some(&cancel),
                0,
                &mut result,
            )
        };
        assert_eq!(status, 0);
        assert!(
            result.cancellation_requested
                && result.tree_quiesced
                && !result.supervision_failed
                && result.response.is_null()
        );
        // SAFETY: free the single result returned to this caller.
        unsafe {
            native::cbm_index_worker_result_free(Some(&mut result));
        }
    });
}

#[test]
fn log_lifecycle() {
    isolated(|_| {
        for (mode, profile, outcome, reply, log) in [
            ("clean", false, 0, true, false),
            ("clean", true, 0, true, true),
            ("truncated", false, 0, false, true),
            ("crash", false, 2, false, true),
        ] {
            // SAFETY: only this child accesses the profile flag, between workers.
            unsafe {
                PROFILE = profile;
            }
            let w = start(
                mode,
                Start {
                    budget: 1 << 30,
                    ..options()
                },
            );
            let result = terminal(&w);
            if cfg!(windows) && mode == "crash" {
                assert_ne!(result.outcome, 0);
            } else {
                assert_eq!(result.outcome, outcome);
            }
            assert_eq!(!result.response.is_null(), reply);
            assert_eq!(path(&w.files.log).exists(), log);
            assert!(!path(&w.files.response).exists());
        }
        let events = EVENTS.lock().unwrap();
        let memory: Vec<_> = events
            .iter()
            .filter(|e| e.contains("index.supervisor.worker_memory"))
            .collect();
        if cfg!(windows) {
            assert_eq!(memory.len(), 1);
            assert!(memory[0].contains("job_limit_bytes=1610612736"));
            assert!(memory[0].contains("peak_job_memory_bytes="));
            assert!(!memory[0].contains("unavailable"));
        } else {
            assert!(memory.is_empty());
        }
    });
}

#[test]
fn heartbeat() {
    isolated(|_| {
        let w = start("heartbeat", options());
        logged(&w, "async worker heartbeat probe ready");
        assert!(
            fs::read_to_string(path(&w.files.log))
                .unwrap()
                .contains("msg=pipeline.discover")
        );
        let r = terminal(&w);
        assert_eq!(r.outcome, 0);
        assert!(!r.response.is_null());
    });
}

#[test]
fn oversize() {
    isolated(|_| {
        let w = start("oversize", options());
        let r = terminal(&w);
        assert!(
            r.response_rejected
                && r.response.is_null()
                && r.tree_quiesced
                && !r.supervision_failed
        );
        assert_eq!(r.outcome, 1);
        assert!(path(&w.files.log).exists());
        assert!(!path(&w.files.response).exists());
    });
}

#[test]
fn silent_exit() {
    isolated(|_| {
        let w = start("silent-exit", options());
        let r = terminal(&w);
        assert_eq!((r.outcome, r.exit_code), (0, 0));
        assert!(r.tree_quiesced && r.response.is_null() && r.response_missing);
        // SAFETY: the worker retains the result and both terminated arrays.
        unsafe {
            assert_eq!(
                CStr::from_ptr(r.last_phase.as_ptr()),
                c"incremental.edge_snapshot"
            );
            assert_eq!(
                CStr::from_ptr(r.worker_log.as_ptr()),
                w.files.log.as_c_str()
            );
            assert_ne!(cbm_mcp_supervised_result_disposition(0, r), 1);
        }
        assert!(path(&w.files.log).metadata().unwrap().len() > 0);
        assert!(EVENTS.lock().unwrap().iter().any(|e| {
            e.contains("index.supervisor.no_response")
                && e.contains("last_phase=incremental.edge_snapshot")
                && e.contains(w.files.log.to_str().unwrap())
        }));
    });
}

#[test]
fn killed_log() {
    isolated(|_| {
        let w = start("buffered-kill", options());
        assert_ne!(terminal(&w).outcome, 0);
        let log = fs::read_to_string(path(&w.files.log)).unwrap();
        for key in [
            r#""event":"index.worker.start""#,
            r#""version":""#,
            r#""pid":""#,
            r#""repo_path":""#,
            "some repo",
            r#""args":""#,
            "buffered-kill",
            "index.worker.buffered_kill_probe",
        ] {
            assert!(log.contains(key), "{log}");
        }
    });
}

#[derive(Default)]
struct Capture {
    lines: Mutex<Vec<String>>,
    render: bool,
}
unsafe extern "C" fn capture(line: Text, ctx: Handle) {
    // SAFETY: each worker borrows its capture until the last poll.
    unsafe {
        let capture = &*ctx.cast::<Capture>();
        capture
            .lines
            .lock()
            .unwrap()
            .push(CStr::from_ptr(line).to_string_lossy().into_owned());
        if capture.render {
            cbm_progress_sink_fn(line);
        }
    }
}
impl Capture {
    fn options(&self) -> Start<'_> {
        Start {
            callback: Some(capture),
            context: std::ptr::from_ref(self).cast_mut().cast(),
            ..options()
        }
    }
    fn cached(&self, w: &Worker, r: &WorkerResult) {
        let before = self.lines.lock().unwrap().len();
        assert!(std::ptr::eq(w.poll().unwrap().unwrap(), r));
        assert_eq!(self.lines.lock().unwrap().len(), before);
    }
}
#[test]
fn async_jobs() {
    isolated(|cache| {
        let captures = [Capture::default(), Capture::default()];
        let before = Instant::now();
        let workers = [0, 1].map(|i| {
            let suffix = ["a", "b"][i];
            let file = |key: &str| {
                CString::new(
                    cache.join(format!("{key}-{suffix}")).to_str().unwrap(),
                )
                .unwrap()
            };
            start(
                "hang-tree",
                Start {
                    budget: 4096 * (i + 1),
                    single: true,
                    marker: Some(&file("marker")),
                    quarantine: Some(&file("quarantine")),
                    ..captures[i].options()
                },
            )
        });
        assert!(before.elapsed() < Duration::from_secs(2));
        assert_ne!(workers[0].files.response, workers[1].files.response);
        assert_ne!(workers[0].files.log, workers[1].files.log);
        for (i, w) in workers.iter().enumerate() {
            assert_ne!(w.files.log, w.files.response);
            for file in [&w.files.log, &w.files.response] {
                assert!(path(file).starts_with(cache.join("logs")));
                let metadata = path(file).metadata().unwrap();
                assert!(metadata.is_file());
                #[cfg(unix)]
                assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
            }
            let suffix = ["a", "b"][i];
            let marker = cache.join(format!("marker-{suffix}"));
            wait(60, || {
                fs::read_to_string(&marker)
                    .is_ok_and(|s| s.contains("descendant="))
            });
            let text = fs::read_to_string(&marker).unwrap();
            assert!(
                text.contains("single=1")
                    && text.contains(marker.to_str().unwrap())
                    && text.contains(
                        cache
                            .join(format!("quarantine-{suffix}"))
                            .to_str()
                            .unwrap()
                    )
                    && text.contains(&format!("budget={}", 4096 * (i + 1)))
            );
            writeln!(
                fs::OpenOptions::new()
                    .append(true)
                    .open(path(&w.files.log))
                    .unwrap(),
                "request-{suffix}-only"
            )
            .unwrap();
        }
        for (key, value) in [
            ("SINGLE_THREAD", "parent-single"),
            ("MARKER_FILE", "parent-marker"),
            ("QUARANTINE_FILE", "parent-quarantine"),
        ] {
            assert_eq!(
                std::env::var(format!("CBM_INDEX_{key}")).unwrap(),
                value
            );
        }
        let mut premature = std::ptr::dangling();
        let before = Instant::now();
        // SAFETY: the worker and writable result slot live through poll.
        assert_eq!(
            unsafe {
                native::cbm_index_worker_poll(Some(&workers[0]), &mut premature)
            },
            0
        );
        assert!(premature.is_null());
        assert!(before.elapsed() < Duration::from_millis(100));
        let before = Instant::now();
        for w in &workers {
            assert!(w.cancel());
        }
        assert!(before.elapsed() < Duration::from_millis(100));
        for (i, w) in workers.iter().enumerate() {
            let r = terminal(w);
            captures[i].cached(w, r);
            assert!(
                r.cancellation_requested
                    && r.forced
                    && r.tree_quiesced
                    && !r.supervision_failed
            );
            assert!(!w.cancel());
            assert!(
                !path(&w.files.response).exists() && path(&w.files.log).exists()
            );
            let lines = captures[i].lines.lock().unwrap();
            assert_eq!(lines.iter().any(|l| l == "request-a-only"), i == 0);
            assert_eq!(lines.iter().any(|l| l == "request-b-only"), i == 1);
        }
    });
}

#[test]
fn backlog() {
    isolated(|_| {
        // SAFETY: this child owns the temporary stream until the sink is detached.
        let stream = unsafe { libc::tmpfile() };
        assert!(!stream.is_null());
        // SAFETY: the stream stays open for every callback.
        unsafe {
            cbm_progress_sink_init(stream);
        }
        let capture = Capture {
            render: true,
            ..Capture::default()
        };
        let w = start("clean", capture.options());
        logged(&w, "async worker clean probe");
        // SAFETY: this isolated parent has one child. Observe its exit without
        // reaping it or draining progress before the backlog has been appended.
        #[cfg(unix)]
        wait(60, || unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            assert_eq!(
                libc::waitid(
                    libc::P_ALL,
                    0,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT
                ),
                0
            );
            info.si_pid() > 0
        });
        #[cfg(windows)]
        {
            use windows_sys::Win32::{
                Foundation::{CloseHandle, WAIT_OBJECT_0},
                System::Threading::{
                    OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
                },
            };
            let log = fs::read_to_string(path(&w.files.log)).unwrap();
            let (_, pid) =
                log.split_once("async worker clean probe pid=").unwrap();
            let pid = pid.lines().next().unwrap().trim().parse().unwrap();
            // SAFETY: this child remains owned by the worker until its first poll.
            unsafe {
                let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
                assert!(!process.is_null());
                let status = WaitForSingleObject(process, 60_000);
                CloseHandle(process);
                assert_eq!(status, WAIT_OBJECT_0);
            }
        }
        let text = "level=info msg=pipeline.discover files=7";
        let json = r#"{"level":"info","event":"pass.start","pass":"structure"}"#;
        {
            let mut log = fs::OpenOptions::new()
                .append(true)
                .open(path(&w.files.log))
                .unwrap();
            writeln!(log, "{text}\n{json}").unwrap();
            for i in 0..1024 {
                writeln!(log, "terminal-backlog-{i:04}").unwrap();
            }
            writeln!(log, "terminal-backlog-sentinel").unwrap();
        }
        let r = terminal(&w);
        assert_eq!(r.outcome, 0);
        capture.cached(&w, r);
        let mut buf = [0u8; 1024];
        // SAFETY: detach the sink before rewinding and closing the live stream.
        let size = unsafe {
            cbm_progress_sink_fini();
            assert_eq!(libc::fseek(stream, 0, libc::SEEK_SET), 0);
            let n = libc::fread(buf.as_mut_ptr().cast(), 1, 1023, stream);
            libc::fclose(stream);
            n
        };
        let rendered = std::str::from_utf8(&buf[..size]).unwrap();
        assert!(
            rendered.contains("Discovering files (7 found)")
                && rendered.contains("[1/9] Building file structure")
        );
        let lines = capture.lines.lock().unwrap();
        assert!(lines.iter().any(|l| l.contains("async worker clean probe")));
        for line in [text, json, "terminal-backlog-sentinel"] {
            assert!(lines.iter().any(|l| l == line));
        }
        assert_eq!(
            lines
                .iter()
                .filter(|l| l.starts_with("terminal-backlog-"))
                .count(),
            1025
        );
    });
}
const RSS: u64 = 64 * 1024 * 1024;
static TIME: AtomicU64 = AtomicU64::new(100);
static CLOCK_CALLS: AtomicI32 = AtomicI32::new(0);
static RSS_CALLS: AtomicI32 = AtomicI32::new(0);
static READINGS: Mutex<Option<Vec<u64>>> = Mutex::new(Some(Vec::new()));
unsafe extern "C" fn clock(_: Handle) -> u64 {
    CLOCK_CALLS.fetch_add(1, Ordering::Relaxed);
    TIME.load(Ordering::Relaxed)
}
unsafe extern "C" fn rss(_: Handle, out: *mut u64, _: Handle) -> i32 {
    let i = RSS_CALLS.fetch_add(1, Ordering::Relaxed) as usize;
    let readings = READINGS.lock().unwrap();
    let Some(values) = readings.as_ref() else {
        return -1;
    };
    let Some(value) = values.get(i).or(values.last()) else {
        return 0;
    };
    // SAFETY: the supervisor supplies a writable output to the probe.
    unsafe {
        out.write(*value);
    }
    1
}
fn limits(
    readings: Option<Vec<u64>>,
    memory: bool,
    duration: bool,
    origin: u64,
) -> Start<'static> {
    *READINGS.lock().unwrap() = readings;
    // Each isolated child uses static callbacks until exit.
    resources::hooks::cbm_index_supervisor_set_resource_hooks_for_testing(
        Some(clock),
        Some(rss),
        null_mut(),
    );
    let mut policy = Policy::default();
    if memory {
        policy.0[2] = Limit {
            enabled: true,
            value: RSS,
        };
    }
    if duration {
        policy.0[3] = Limit {
            enabled: true,
            value: 1000,
        };
    }
    Start {
        policy,
        origin,
        ..options()
    }
}
fn running(w: &Worker) {
    assert!(w.poll().unwrap().is_none());
}
fn duration_result(w: &Worker) {
    let r = terminal(w);
    assert_eq!(
        (
            r.violation.resource,
            r.violation.observed,
            r.violation.limit
        ),
        (4, 1001, 1000)
    );
    assert_ne!(r.outcome, 3);
    assert!(r.tree_quiesced);
}
#[test]
fn disabled_limits() {
    isolated(|_| {
        let w = start("clean", limits(Some(vec![u64::MAX]), false, false, 0));
        assert!(w.files.fence().is_none());
        let r = terminal(&w);
        assert_eq!(RSS_CALLS.load(Ordering::Relaxed), 0);
        assert_eq!(CLOCK_CALLS.load(Ordering::Relaxed), 0);
        assert_eq!(r.violation.resource, 0);
        assert!(!r.resource_probe_failed && !r.publication_committed);
    });
}
#[test]
fn charged_rss() {
    isolated(|_| {
        let w = start(
            "hang-tree",
            limits(Some(vec![RSS, RSS + 1]), true, false, 0),
        );
        running(&w);
        TIME.store(350, Ordering::Relaxed);
        let r = terminal(&w);
        assert_eq!(
            (
                r.violation.resource,
                r.violation.observed,
                r.violation.limit
            ),
            (3, RSS + 1, RSS)
        );
        assert!(
            !r.cancellation_requested
                && r.tree_quiesced
                && !r.supervision_failed
        );
        assert!(std::ptr::eq(w.poll().unwrap().unwrap(), r));
    });
}
#[test]
fn duration() {
    isolated(|_| {
        let w = start("hang-tree", limits(Some(vec![]), false, true, 0));
        TIME.store(1100, Ordering::Relaxed);
        running(&w);
        TIME.store(1101, Ordering::Relaxed);
        duration_result(&w);
    });
}
#[test]
fn retries() {
    isolated(|_| {
        let first = start("hang-tree", limits(Some(vec![]), false, true, 100));
        TIME.store(500, Ordering::Relaxed);
        running(&first);
        assert!(first.cancel());
        terminal(&first);
        drop(first);
        TIME.store(1101, Ordering::Relaxed);
        let second = start("hang-tree", limits(Some(vec![]), false, true, 100));
        duration_result(&second);
    });
}
#[test]
fn quiet_timeout() {
    isolated(|_| {
        let w = start("hang-tree", limits(Some(vec![]), false, true, 100));
        let r = terminal(&w);
        assert_eq!((r.outcome, r.violation.resource), (3, 0));
        assert!(!r.resource_probe_failed);
        assert!(CLOCK_CALLS.load(Ordering::Relaxed) > 0);
    });
}
#[test]
fn cancel_first() {
    isolated(|_| {
        let w = start("hang-tree", limits(Some(vec![RSS + 1]), true, true, 0));
        TIME.store(2000, Ordering::Relaxed);
        assert!(w.cancel());
        let r = terminal(&w);
        assert!(
            r.cancellation_requested
                && r.tree_quiesced
                && !r.resource_probe_failed
        );
        assert_eq!(r.violation.resource, 0);
        assert_eq!(RSS_CALLS.load(Ordering::Relaxed), 0);
    });
}
#[test]
fn failed_probes() {
    isolated(|_| {
        let w = start("hang-tree", limits(None, true, false, 0));
        running(&w);
        running(&w);
        assert_eq!(RSS_CALLS.load(Ordering::Relaxed), 1);
        for time in [350, 600] {
            TIME.store(time, Ordering::Relaxed);
            running(&w);
        }
        let r = terminal(&w);
        assert!(
            r.resource_probe_failed
                && !r.cancellation_requested
                && r.tree_quiesced
        );
        assert_eq!(r.violation.resource, 3);
        assert_eq!(RSS_CALLS.load(Ordering::Relaxed), 3);
    });
}
fn publication(worker_first: bool) {
    isolated(|cache| {
        let marker =
            CString::new(cache.join("marker").to_str().unwrap()).unwrap();
        let w = start(
            "hang-tree",
            Start {
                marker: Some(&marker),
                ..limits(Some(vec![]), false, true, 100)
            },
        );
        let fence = w.files.fence().unwrap();
        let expected = format!("fence={}\n", fence.to_str().unwrap());
        wait(60, || {
            fs::read_to_string(path(&marker))
                .is_ok_and(|s| s.contains(&expected))
        });
        let claim = || {
            // SAFETY: this isolated child lends the live fence only for the claim.
            unsafe {
                cbm_index_set_worker_publish_fence(fence.as_ptr());
                let claimed = cbm_index_worker_claim_publication();
                cbm_index_set_worker_publish_fence(null());
                claimed
            }
        };
        if worker_first {
            assert!(claim());
        }
        TIME.store(1101, Ordering::Relaxed);
        running(&w);
        if worker_first {
            let calls = CLOCK_CALLS.load(Ordering::Relaxed);
            running(&w);
            assert_eq!(CLOCK_CALLS.load(Ordering::Relaxed), calls);
            assert!(w.cancel());
            let r = terminal(&w);
            assert!(
                r.cancellation_requested
                    && !r.resource_probe_failed
                    && r.publication_committed
                    && r.tree_quiesced
            );
            assert_eq!(r.violation.resource, 0);
            assert_eq!(
                EVENTS
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|e| e.contains(
                        "index.supervisor.resource_limit_after_publication"
                    ))
                    .count(),
                1
            );
        } else {
            assert!(!claim());
            let r = terminal(&w);
            assert_eq!((r.violation.resource, r.violation.observed), (4, 1001));
            assert!(
                !r.publication_committed
                    && !r.cancellation_requested
                    && r.tree_quiesced
            );
            assert!(!path(fence).exists());
        }
    });
}
#[test]
fn supervisor_claim() {
    publication(false);
}
#[test]
fn worker_claim() {
    publication(true);
}
