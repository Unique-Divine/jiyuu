use super::{
    code_filter_test::{PROJECT, fixture},
    server_test::{logging, logs},
    *,
};
use std::{
    io::Write,
    path::PathBuf,
    time::{Duration, Instant},
};

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_mcp_server_set_search_scan_command_for_test(s: Handle, cmd: Text);
    fn cbm_mcp_server_set_search_scan_timeout_for_test(
        s: Handle,
        ms: u64,
        set: bool,
    );
    fn cbm_mcp_server_set_search_output_limit_for_test(s: Handle, bytes: usize);
    fn cbm_mcp_server_set_search_scratch_dir_for_test(s: Handle, dir: Text);
    fn cbm_mcp_server_set_command_test_hook(
        s: Handle,
        hook: Option<Begin>,
        ctx: Handle,
    );
    fn cbm_log_set_level(level: i32);
}

fn timeout(s: &Server, ms: Option<u64>) {
    // SAFETY: the fixture owns the live server throughout setup.
    unsafe {
        cbm_mcp_server_set_search_scan_timeout_for_test(
            s.0,
            ms.unwrap_or_default(),
            ms.is_some(),
        )
    };
}
#[cfg(windows)]
const NOOP: &CStr = c"cd .";
#[cfg(not(windows))]
const NOOP: &CStr = c":";

fn command(s: &Server, cmd: &'static CStr) {
    // SAFETY: the command lives for the process lifetime.
    unsafe {
        cbm_mcp_server_set_search_scan_command_for_test(s.0, cmd.as_ptr())
    };
}
fn cancel(s: &Server) {
    // SAFETY: each test begins one scope and ends it after dispatch.
    unsafe {
        assert!(cbm_mcp_server_request_scope_begin(s.0));
        assert!(cbm_mcp_server_cancel_active(s.0));
    }
}
fn args() -> Value {
    json!({"project":PROJECT,"pattern":"HandleRequest"})
}
fn filtered() -> Value {
    json!({"project":PROJECT,"pattern":"HandleRequest","file_pattern":"*.go"})
}
fn search(s: &Server) -> String {
    s.call("search_code", filtered())
}

fn entries(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    if !dir.exists() {
        return Vec::new();
    }
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|file| {
            file.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(prefix)
        })
        .collect()
}
fn clean(root: &Path) {
    assert!(entries(root, "cbm-search-").is_empty());
    assert!(entries(&root.join("logs"), ".mcp-command-").is_empty());
}

enum Action {
    Cancel,
    Fill,
    Reject,
    Observe,
}
struct ScanProbe<'a> {
    root: &'a Path,
    action: Action,
    server: Handle,
    calls: usize,
    observed: bool,
}
impl<'a> ScanProbe<'a> {
    fn new(root: &'a Path, action: Action) -> Self {
        Self {
            root,
            action,
            server: null_mut(),
            calls: 0,
            observed: false,
        }
    }
    fn install(&mut self, s: &Server) {
        self.server = s.0;
        // SAFETY: the probe stays in place through synchronous dispatch.
        unsafe {
            cbm_mcp_server_set_command_test_hook(
                s.0,
                Some(on_command),
                std::ptr::from_mut(self).cast(),
            )
        };
    }
}
unsafe extern "C" fn on_command(ctx: Handle, _command: Text) -> bool {
    // SAFETY: install lends this probe for one synchronous call.
    let probe = unsafe { &mut *ctx.cast::<ScanProbe<'_>>() };
    probe.calls += 1;
    match probe.action {
        Action::Cancel => {
            // SAFETY: the callback runs on the live server that registered it.
            probe.observed =
                unsafe { cbm_mcp_server_cancel_active(probe.server) };
        }
        Action::Fill => {
            // Deliberately consume the one-second budget before exceeding the byte limit.
            let end = Instant::now() + Duration::from_millis(1100);
            while let Some(left) = end.checked_duration_since(Instant::now()) {
                std::thread::park_timeout(left);
            }
            if let Some(file) =
                entries(&probe.root.join("logs"), ".mcp-command-").first()
            {
                probe.observed = fs::OpenOptions::new()
                    .append(true)
                    .open(file)
                    .and_then(|mut f| f.write_all(b"bounded-output-sentinel\n"))
                    .is_ok();
            }
        }
        Action::Reject => {
            probe.observed = entries(probe.root, "cbm-search-").len() == 1;
            return false;
        }
        Action::Observe => {}
    }
    true
}

fn logged(s: &Server, id: u32, arguments: Value, fields: &[&str]) -> String {
    logging(false);
    // SAFETY: the logger is private to this child process.
    unsafe { cbm_log_set_level(1) };
    let r=s.reply(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"search_code","arguments":arguments}}).to_string());
    check(logs().last().unwrap(), fields, &["HandleRequest", PROJECT]);
    r
}

#[test]
fn cancelled_log() {
    isolated(|root| {
        let mut probe = ScanProbe::new(root, Action::Cancel);
        let s = fixture(root);
        command(&s, NOOP);
        probe.install(&s);
        let r = logged(
            &s,
            1,
            filtered(),
            &[
                "msg=mcp.request",
                "tool=search_code",
                "cancelled=true",
                "timed_out=false",
            ],
        );
        assert!(probe.observed);
        error(&r, "cancelled");
        clean(root);
    });
}

#[test]
fn timeout_log() {
    isolated(|root| {
        let s = fixture(root);
        timeout(&s, Some(0));
        logged(
            &s,
            2,
            args(),
            &[
                "status=timeout",
                "timed_out=true",
                "cancelled=false",
                "handler_duration_ms=",
                "response_serialization_ms=",
            ],
        );
    });
}

#[test]
fn output_limit() {
    isolated(|root| {
        let s = fixture(root);
        // SAFETY: the live server copies the limit.
        unsafe { cbm_mcp_server_set_search_output_limit_for_test(s.0, 512) };
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(root.join("src/handler.go"))
            .unwrap();
        for i in 0..256 {
            writeln!(file, "func HandleRequest{i}() error {{ return nil }}")
                .unwrap();
        }
        drop(file);
        error(&search(&s), "output exceeded");
        clean(root);
    });
}

#[test]
fn metacharacters() {
    isolated(|root| {
        let file = "we'ird ;na\x60me$.go";
        fs::write(root.join(file),"package main\n\nfunc HandleHostile2634() error {\n\treturn nil\n}\n").unwrap();
        let p = "search-argv-metachar";
        let r = Server::embedded(p, root).call(
            "search_code",
            json!({"project":p,"pattern":"HandleHostile2634","format":"json"}),
        );
        success(&r);
        assert!(content(&r).contains(file));
        assert_eq!(inner(&r)["total_grep_matches"], 1);
    });
}

#[test]
fn absent_symbol() {
    isolated(|root| {
        fs::write(root.join("handler.go"),"package main\n\nfunc HandlePresent2634() error {\n\treturn nil\n}\n").unwrap();
        let p = "search-argv-nomatch";
        let r = Server::embedded(p, root).call(
            "search_code",
            json!({"project":p,"pattern":"NoSuchSymbol2634","format":"json"}),
        );
        success(&r);
        assert_eq!(inner(&r)["total_grep_matches"], 0);
        assert_eq!(inner(&r)["total_relation"], "eq");
    });
}

#[test]
fn glob() {
    isolated(|root| {
        fs::write(
            root.join("handler.py"),
            "def handle_python2634():\n    return 1\n",
        )
        .unwrap();
        let p = "search-argv-glob";
        let s = Server::embedded(p, root);
        let args =
            json!({"project":p,"pattern":"handle_python2634","format":"json"});
        let mut go = args.clone();
        go["file_pattern"] = json!("*.go");
        for (a, n) in [(go, 0), (args, 1)] {
            let r = s.call("search_code", a);
            success(&r);
            assert_eq!(content(&r).contains("handler.py"), n == 1);
            assert_eq!(inner(&r)["total_grep_matches"], n);
        }
    });
}

#[test]
fn deadline_reset() {
    isolated(|root| {
        let scratch = path(root);
        let s = fixture(root);
        // SAFETY: scratch outlives the server.
        unsafe {
            cbm_mcp_server_set_search_scratch_dir_for_test(s.0, scratch.as_ptr())
        };
        timeout(&s, Some(0));
        let r = search(&s);
        error(&r, "request_timeout");
        check(
            &r,
            &[
                r#""text":"search_code scan exceeded its execution deadline""#,
                r#""structuredContent":{"code":"request_timeout","message":"search_code scan exceeded its execution deadline"}"#,
            ],
            &["src/handler.go", "return nil"],
        );
        if root.join("logs").exists() {
            clean(root);
        }
        assert!(entries(root, "cbm-search-").is_empty());
        timeout(&s, None);
        let r = search(&s);
        success(&r);
        assert!(r.contains("src/handler.go"));
    });
}

#[test]
fn per_server() {
    isolated(|root| {
        let other = TempDir::new();
        let a = fixture(root);
        let b = fixture(&other.0);
        timeout(&a, Some(0));
        assert!(search(&a).contains("request_timeout"));
        let r = search(&b);
        success(&r);
        assert!(r.contains("src/handler.go"));
    });
}

#[test]
fn setup_precedence() {
    let tmp = TempDir::new();
    let blocker = tmp.0.join("not-a-directory");
    fs::write(&blocker, []).unwrap();
    isolated_with_env(&[("CBM_CACHE_DIR", blocker.to_str().unwrap())], |root| {
        let s = fixture(root);
        timeout(&s, Some(0));
        cancel(&s);
        check(
            &s.call("search_code", args()),
            &["cancelled"],
            &["request_timeout", "contained command"],
        );
        // SAFETY: cancel began the active request on this server.
        unsafe { cbm_mcp_server_request_scope_end(s.0) };
        check(
            &s.call("search_code", args()),
            &["request_timeout"],
            &["contained command"],
        );
    });
}

#[test]
fn live_child() {
    isolated(|root| {
        let scratch = path(root);
        let s = fixture(root);
        // SAFETY: scratch outlives the server.
        unsafe {
            cbm_mcp_server_set_search_scratch_dir_for_test(s.0, scratch.as_ptr())
        };
        #[cfg(windows)]
        command(&s, cr#"echo deadline-partial-output & powershell.exe -NoProfile -Command "Start-Sleep -Seconds 6""#);
        #[cfg(not(windows))]
        command(
            &s,
            c"printf 'deadline-partial-output\\n'; trap '' TERM; sleep 6",
        );
        timeout(&s, Some(100));
        let start = Instant::now();
        let r = s.call("search_code", args());
        assert!(start.elapsed() < Duration::from_secs(3));
        error(&r, "request_timeout");
        assert!(!r.contains("deadline-partial-output"));
        clean(root);
    });
}

#[test]
fn cancellation_before_deadline() {
    isolated(|root| {
        let s = fixture(root);
        timeout(&s, Some(0));
        cancel(&s);
        let r = search(&s);
        error(&r, "cancelled");
        assert!(!r.contains("request_timeout"));
        // SAFETY: cancel began the active request on this server.
        unsafe { cbm_mcp_server_request_scope_end(s.0) };
    });
}

#[test]
fn deadline_before_limit() {
    isolated(|root| {
        let mut probe = ScanProbe::new(root, Action::Fill);
        let s = fixture(root);
        command(&s, NOOP);
        probe.install(&s);
        timeout(&s, Some(1000));
        // SAFETY: the server copies the byte limit.
        unsafe { cbm_mcp_server_set_search_output_limit_for_test(s.0, 1) };
        let r = search(&s);
        assert!(probe.observed);
        error(&r, "request_timeout");
        assert!(!r.contains("output exceeded"));
        clean(root);
    });
}

#[test]
fn rejection() {
    isolated(|root| {
        let scratch = path(root);
        let mut probe = ScanProbe::new(root, Action::Reject);
        let s = fixture(root);
        // SAFETY: scratch outlives the server.
        unsafe {
            cbm_mcp_server_set_search_scratch_dir_for_test(s.0, scratch.as_ptr())
        };
        command(&s, NOOP);
        probe.install(&s);
        let r = search(&s);
        assert_eq!(probe.calls, 1);
        assert!(probe.observed);
        error(&r, "contained command could not complete");
        assert!(!r.contains("src/handler.go"));
        clean(root);
    });
}

#[test]
fn scratch_failure() {
    isolated(|root| {
        let blocker = root.join("not-a-directory");
        fs::write(&blocker, []).unwrap();
        let scratch = path(&blocker);
        let mut probe = ScanProbe::new(root, Action::Observe);
        let s = fixture(root);
        // SAFETY: scratch outlives the server.
        unsafe {
            cbm_mcp_server_set_search_scratch_dir_for_test(s.0, scratch.as_ptr())
        };
        probe.install(&s);
        let r=s.call("search_code",json!({"pattern":"HandleRequest","project":PROJECT,"path_filter":"^cbm_leak_probe/"}));
        error(&r, "cannot create temp file");
        assert_eq!(probe.calls, 0);
        assert!(entries(root, "cbm-search-").is_empty());
        fs::remove_file(blocker).unwrap();
    });
}

#[test]
fn exit_one() {
    isolated(|root| {
        let s = fixture(root);
        #[cfg(windows)]
        command(&s, c"exit /b 1");
        #[cfg(not(windows))]
        command(&s, c"exit 1");
        let r = s.call("search_code", args());
        error(&r, "contained command could not complete");
        assert!(!r.contains("total_grep_matches: 0"));
    });
}

#[test]
fn empty_routes() {
    isolated(|root| {
        let scoped = fixture(root);
        let direct = Server::embedded("direct-search", root);
        for (s, p) in [(&scoped, PROJECT), (&direct, "direct-search")] {
            let r = s.call(
                "search_code",
                json!({"project":p,"pattern":"DefinitelyAbsentSymbol"}),
            );
            success(&r);
            assert!(r.contains("total_grep_matches: 0"));
        }
    });
}

#[test]
fn non_regular() {
    isolated(|root| {
        let s = fixture(root);
        fs::create_dir(root.join("indexed-dir")).unwrap();
        for (name, file) in [
            ("indexed-dir", "indexed-dir"),
            ("missing.go", "missing.go"),
            ("handler.go", "src/handler.go"),
            ("other.go", "vendor/other.go"),
        ] {
            s.node(
                PROJECT,
                "File",
                name,
                &format!("{}.{}", PROJECT, file.replace('/', ".")),
                file,
                1..=1,
            );
        }
        let r = s.call("search_code", args());
        success(&r);
        assert!(r.contains("src/handler.go"));
        fs::remove_dir(root.join("indexed-dir")).unwrap();
    });
}
