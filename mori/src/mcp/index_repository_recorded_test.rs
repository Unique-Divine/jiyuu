//! Replays recorded calls of index_repository. The C handler wrote the
//! responses in `testdata/index_repository.jsonl`.
//!
//! The calls run in order over one cache directory, so a later call sees the
//! indexes and the edits of the earlier ones. To add calls, append lines
//! without a `result` and run this test with `MORI_RECORD_RESPONSES=1`, which
//! rewrites every response in the file.
//!
//! A call with a daemon executor runs on a thread with the 256 KiB stack of a
//! daemon request. The other calls index in this process, as a worker does.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs, ptr, thread};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::hook_augment::HookServer;

const CALLS: &str = include_str!("testdata/index_repository.jsonl");
const GRAPHS: &str = include_str!("testdata/index_repository.sql");
/// The replay runs alone in a child process, because the server reads the
/// cache directory from the environment.
const CHILD: &str = "MORI_REPLAY_DIR";
const RECORD: &str = "MORI_RECORD_RESPONSES";
const REQUEST_STACK: usize = 256 * 1024;
const WORKER_STACK: usize = 8 * 1024 * 1024;

type Executor = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *const c_char,
    bool,
) -> *mut c_char;
type Status = unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_char;
type NamedOwner =
    unsafe extern "C" fn(*mut c_void, *const c_char, *mut *mut c_char) -> bool;
type GuardBegin = unsafe extern "C" fn(*mut c_void, *const c_char) -> bool;
type GuardEnd = unsafe extern "C" fn(*mut c_void, *const c_char);

// Other modules declare the same C functions with their own types.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_alloc_init();
    fn cbm_mcp_server_new(store_path: *const c_char) -> *mut HookServer;
    fn cbm_mcp_server_free(server: *mut HookServer);
    fn cbm_mcp_server_request_scope_begin(server: *mut HookServer) -> bool;
    fn cbm_mcp_server_cancel_active(server: *mut c_void) -> bool;
    fn cbm_mcp_server_set_session_context(
        server: *mut HookServer,
        root: *const c_char,
        allowed_root: *const c_char,
    ) -> bool;
    fn cbm_mcp_server_set_index_executor(
        server: *mut HookServer,
        executor: Executor,
        context: *mut c_void,
    );
    fn cbm_mcp_server_set_index_status_provider(
        server: *mut HookServer,
        provider: Status,
        context: *mut c_void,
    );
    fn cbm_mcp_server_set_index_named_owner(
        server: *mut HookServer,
        resolve: NamedOwner,
        context: *mut c_void,
    );
    fn cbm_mcp_server_set_project_mutation_guard(
        server: *mut HookServer,
        begin: GuardBegin,
        end: GuardEnd,
        context: *mut c_void,
    );
    fn cbm_mcp_server_set_config(server: *mut HookServer, config: *mut c_void);
    fn cbm_mcp_handle_tool(
        server: *mut HookServer,
        tool: *const c_char,
        arguments: *const c_char,
    ) -> *mut c_char;
    fn cbm_mcp_text_result(text: *const c_char, error: bool) -> *mut c_char;
    fn cbm_mcp_heap_strdup(text: *const c_char) -> *mut c_char;
    fn cbm_store_open_path(path: *const c_char) -> *mut c_void;
    fn cbm_store_get_db(store: *mut c_void) -> *mut rusqlite::ffi::sqlite3;
    fn cbm_store_close(store: *mut c_void);
}

// The settings module defines these with its own handle type.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_config_open(directory: *const c_char) -> *mut c_void;
    fn cbm_config_set(
        config: *mut c_void,
        key: *const c_char,
        value: *const c_char,
    ) -> c_int;
    fn cbm_config_close(config: *mut c_void);
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Call {
    /// What the call shows.
    note: String,
    args: String,
    /// Files with new text from this call on. `null` deletes the file.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    edit: BTreeMap<String, Option<String>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    config: BTreeMap<String, String>,
    /// Serve the call as a daemon session with this root.
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    allowed_root: Option<String>,
    /// The project that the daemon watches under its own name.
    #[serde(skip_serializing_if = "Option::is_none")]
    watched: Option<String>,
    /// Daemon callbacks that fail.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    refuse: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    cancelled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    guard: Option<Guard>,
    result: String,
    /// The projects whose lease the call took (`+`) and returned (`-`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    leases: Vec<String>,
    /// The reply of the call that `Guard::Contended` started.
    #[serde(skip_serializing_if = "String::is_empty")]
    second: String,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Guard {
    Allow,
    /// Refuse the second lease.
    DenySecond,
    /// Cancel the request while it takes its first lease.
    Cancel,
    /// Run the same call on a second server while the first holds the lease.
    Contended,
}

struct Session {
    server: *mut HookServer,
    guard: Option<Guard>,
    leases: Vec<String>,
    args: CString,
    second: String,
    watched: Option<CString>,
    refuse: bool,
}

unsafe extern "C" fn begin(
    context: *mut c_void,
    project: *const c_char,
) -> bool {
    // SAFETY: The server lends the session and the name on this thread.
    let (session, project) =
        unsafe { (&mut *context.cast::<Session>(), CStr::from_ptr(project)) };
    let taken = session.leases.len();
    if session.guard == Some(Guard::DenySecond) && taken == 1 {
        return false;
    }
    session
        .leases
        .push(format!("+{}", project.to_str().unwrap()));
    if taken == 0 && session.guard == Some(Guard::Cancel) {
        // SAFETY: The request that takes the lease is active.
        assert!(unsafe { cbm_mcp_server_cancel_active(session.server.cast()) });
    }
    if taken == 0 && session.guard == Some(Guard::Contended) {
        // SAFETY: The second server lives for this block only.
        session.second = unsafe {
            let server = cbm_mcp_server_new(ptr::null());
            cbm_mcp_server_set_project_mutation_guard(
                server,
                deny,
                ignore_end,
                ptr::null_mut(),
            );
            let reply = take(cbm_mcp_handle_tool(
                server,
                c"index_repository".as_ptr(),
                session.args.as_ptr(),
            ));
            cbm_mcp_server_free(server);
            reply
        };
    }
    true
}

unsafe extern "C" fn end(context: *mut c_void, project: *const c_char) {
    // SAFETY: As for `begin`.
    let (session, project) =
        unsafe { (&mut *context.cast::<Session>(), CStr::from_ptr(project)) };
    session
        .leases
        .push(format!("-{}", project.to_str().unwrap()));
}

unsafe extern "C" fn deny(_: *mut c_void, _: *const c_char) -> bool {
    false
}

unsafe extern "C" fn ignore_end(_: *mut c_void, _: *const c_char) {}

/// Answer with what the daemon would receive.
unsafe extern "C" fn execute(
    context: *mut c_void,
    root: *const c_char,
    args: *const c_char,
    is_async: bool,
) -> *mut c_char {
    // SAFETY: The server lends the session and both strings.
    unsafe {
        if (*context.cast::<Session>()).refuse {
            return ptr::null_mut();
        }
        let text = format!(
            "async={is_async} root={} args={}",
            CStr::from_ptr(root).to_str().unwrap(),
            CStr::from_ptr(args).to_str().unwrap()
        );
        cbm_mcp_text_result(CString::new(text).unwrap().as_ptr(), false)
    }
}

unsafe extern "C" fn status(
    context: *mut c_void,
    project: *const c_char,
) -> *mut c_char {
    // SAFETY: As for `execute`.
    unsafe {
        if (*context.cast::<Session>()).refuse {
            return ptr::null_mut();
        }
        let text =
            format!("status of {}", CStr::from_ptr(project).to_str().unwrap());
        cbm_mcp_text_result(CString::new(text).unwrap().as_ptr(), false)
    }
}

unsafe extern "C" fn named_owner(
    context: *mut c_void,
    _root: *const c_char,
    owner: *mut *mut c_char,
) -> bool {
    // SAFETY: As for `execute`, and the server lends the out parameter.
    unsafe {
        let session = &*context.cast::<Session>();
        if let Some(watched) = &session.watched {
            *owner = cbm_mcp_heap_strdup(watched.as_ptr());
        }
        !session.refuse
    }
}

/// # Safety
/// `reply` is an owned C string.
unsafe fn take(reply: *mut c_char) -> String {
    assert!(!reply.is_null());
    // SAFETY: The caller passes ownership of a terminated string.
    unsafe {
        let text = CStr::from_ptr(reply).to_str().unwrap().to_owned();
        libc::free(reply.cast());
        text
    }
}

fn create_graph(path: &Path, sql: &str) {
    let path = CString::new(path.to_str().expect("UTF-8 path")).unwrap();
    // SAFETY: The path is terminated, the borrowed connection stays open while
    // the store lives, and the store is closed once.
    unsafe {
        let store = cbm_store_open_path(path.as_ptr());
        assert!(!store.is_null(), "open {path:?}");
        Connection::from_handle(cbm_store_get_db(store))
            .expect("borrow the store's connection")
            .execute_batch(sql)
            .expect("fill the graph");
        cbm_store_close(store);
    }
}

fn write(path: &Path, text: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
}

fn commit(dir: &Path) {
    git(dir, &["init", "-q", "--template=", "-b", "main"]);
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "one"]);
}

fn write_repositories(dir: &Path) {
    let app = dir.join("app");
    write(
        &app.join("main.go"),
        "package main\n\nfunc main() {\n\thelper()\n}\n\nfunc helper() {}\n",
    );
    write(
        &app.join("lib/util.py"),
        "def total(items):\n    return sum(items)\n\n\ndef mean(items):\n    return total(items) / len(items)\n",
    );
    commit(&app);

    // Files that parse in part, parse nowhere, or are left out on purpose.
    let gaps = dir.join("gaps");
    let filler = "int good(void) {\n    return 1;\n}\n".repeat(12);
    for file in 0..7 {
        write(
            &gaps.join(format!("partial{file}.c")),
            format!("{filler}int broken( {{ ] = ;\n{filler}"),
        );
        write(&gaps.join(format!("skip{file}.log")), "x\n");
        write(&gaps.join(format!("out{file}/node_modules/a.js")), "x\n");
    }
    write(&gaps.join("noise.c"), ")))) ]]]] }}}} ((((\n".repeat(20));
    write(&gaps.join(".gitignore"), "*.log\n");
    commit(&gaps);

    write(&dir.join("plain/one.py"), "def one():\n    return 1\n");
    write(&dir.join("shared/one.py"), "def one():\n    return 1\n");
    write(&dir.join("twice/one.py"), "def one():\n    return 1\n");
    write(
        &dir.join("größe \"q\"/one.py"),
        "def one():\n    return 1\n",
    );
    write(&dir.join("adr/.codebase-memory/adr.md"), "## PURPOSE\nx\n");
    write(&dir.join("adr/one.py"), "def one():\n    return 1\n");
    write(&dir.join("file.py"), "def one():\n    return 1\n");
    for name in ["empty", "services"] {
        fs::create_dir(dir.join(name)).unwrap();
    }

    let trunk = dir.join("trunk");
    write(&trunk.join("one.py"), "def one():\n    return 1\n");
    commit(&trunk);
    git(
        &trunk,
        &["worktree", "add", "-q", "-b", "side", "../linked"],
    );
}

/// Hide the test directory, the project names that come from it, the times in
/// log names and elapsed milliseconds, and the order of a directory.
fn stable(reply: &str, dir: &str) -> String {
    let slug = dir.trim_start_matches('/').replace(['/', '.'], "-");
    let reply = reply.replace(dir, "@ROOT@").replace(&slug, "@NAME@");
    let reply = reply.replace("second, first", "first, second");
    let reply = mask(&reply, "skip", |c| c.is_ascii_digit());
    let reply = mask(&reply, "\"out", |c| c.is_ascii_digit());
    let reply = mask(&reply, "elapsed_ms\\\":", |c| "0123456789.e-".contains(c));
    let reply = mask(&reply, "elapsed_ms\":", |c| "0123456789.e-".contains(c));
    // <project>-<seconds>.log
    let mut parts = reply.split(".log").peekable();
    let mut out = String::new();
    while let Some(part) = parts.next() {
        let digits = part.trim_end_matches(|c: char| c.is_ascii_digit());
        if parts.peek().is_some() && part.len() - digits.len() >= 10 {
            out.push_str(digits);
            out.push_str("@TIME@");
        } else {
            out.push_str(part);
        }
        if parts.peek().is_some() {
            out.push_str(".log");
        }
    }
    out
}

/// Write 0 for the number after each `key`.
fn mask(text: &str, key: &str, number: impl Fn(char) -> bool) -> String {
    let mut parts = text.split(key);
    let mut out = parts.next().unwrap().to_owned();
    for part in parts {
        out.push_str(key);
        let rest = part.trim_start_matches(&number);
        if rest.len() < part.len() {
            out.push('0');
        }
        out.push_str(rest);
    }
    out
}

fn run(call: &mut Call, dir: &Path) {
    let root = dir.to_str().unwrap();
    let name = root.trim_start_matches('/').replace(['/', '.'], "-");
    let local =
        |text: &str| text.replace("@ROOT@", root).replace("@NAME@", &name);
    let c_text = |text: &str| CString::new(local(text)).unwrap();
    let depth = |text: String| {
        ["126", "127", "1600", "100000"]
            .iter()
            .fold(text, |text, levels| {
                let count = levels.parse().unwrap();
                let deep = format!("{}{}", "[".repeat(count), "]".repeat(count));
                text.replace(&format!("@DEEP{levels}@"), &deep)
            })
    };
    let args = CString::new(depth(local(&call.args))).unwrap();
    let mut session = Session {
        server: ptr::null_mut(),
        guard: call.guard,
        leases: Vec::new(),
        args: args.clone(),
        second: String::new(),
        watched: call.watched.as_deref().map(c_text),
        refuse: call.refuse,
    };
    // SAFETY: This function owns the server and the configuration and frees
    // them last. The session outlives the server, and a cancelled scope is
    // still active when the tool runs.
    let reply = unsafe {
        let server = cbm_mcp_server_new(ptr::null());
        session.server = server;
        let context: *mut c_void = (&raw mut session).cast();
        let mut config = ptr::null_mut();
        if !call.config.is_empty() {
            config = cbm_config_open(c_text("@ROOT@/config").as_ptr());
            for (key, value) in &call.config {
                let (key, value) = (c_text(key), c_text(value));
                cbm_config_set(config, key.as_ptr(), value.as_ptr());
            }
            cbm_mcp_server_set_config(server, config);
        }
        if let Some(session_root) = &call.session {
            let allowed = call.allowed_root.as_deref().map(c_text);
            assert!(cbm_mcp_server_set_session_context(
                server,
                c_text(session_root).as_ptr(),
                allowed.as_ref().map_or(ptr::null(), |root| root.as_ptr()),
            ));
            cbm_mcp_server_set_index_executor(server, execute, context);
            cbm_mcp_server_set_index_status_provider(server, status, context);
            cbm_mcp_server_set_index_named_owner(server, named_owner, context);
        }
        if call.guard.is_some() {
            cbm_mcp_server_set_project_mutation_guard(
                server, begin, end, context,
            );
        }
        if call.cancelled {
            assert!(cbm_mcp_server_request_scope_begin(server));
            assert!(cbm_mcp_server_cancel_active(server.cast()));
        }
        let reply = take(cbm_mcp_handle_tool(
            server,
            c"index_repository".as_ptr(),
            args.as_ptr(),
        ));
        cbm_mcp_server_free(server);
        if !config.is_null() {
            cbm_config_close(config);
        }
        reply
    };
    call.result = stable(&reply, root);
    call.second = stable(&session.second, root);
    call.leases = session
        .leases
        .iter()
        .map(|lease| stable(lease, root))
        .collect();
}

fn replay(dir: &Path) -> String {
    // SAFETY: An index needs this before the first use of SQLite.
    unsafe { cbm_alloc_init() };
    write_repositories(dir);
    let cache = dir.join("cache");
    let root = dir.to_str().unwrap();
    for section in GRAPHS.replace("@ROOT@", root).split("-- graph: ").skip(1) {
        let (name, sql) = section.split_once('\n').expect("a section body");
        create_graph(&cache.join(format!("{name}.db")), sql);
    }
    fs::write(cache.join("broken.db"), "not a database ".repeat(600)).unwrap();
    env::set_current_dir(dir.join("plain")).unwrap();

    let mut lines = String::new();
    for line in CALLS.lines() {
        let mut call: Call = serde_json::from_str(line).unwrap();
        let recorded = (
            call.result.clone(),
            call.second.clone(),
            call.leases.clone(),
        );
        for (path, text) in &call.edit {
            match text {
                Some(text) => write(&dir.join(path), text),
                None => fs::remove_file(dir.join(path)).unwrap(),
            }
        }
        for (key, value) in &call.env {
            // SAFETY: This child process runs one test, and no server thread
            // is alive between two calls.
            unsafe { env::set_var(key, value.replace("@ROOT@", root)) };
        }
        let stack = match call.session {
            Some(_) => REQUEST_STACK,
            None => WORKER_STACK,
        };
        let note = call.note.clone();
        let call = thread::scope(|scope| {
            thread::Builder::new()
                .stack_size(stack)
                .spawn_scoped(scope, move || {
                    run(&mut call, dir);
                    call
                })
                .unwrap()
                .join()
                .unwrap_or_else(|_| panic!("{note}"))
        });
        for key in call.env.keys() {
            // SAFETY: As above.
            unsafe { env::remove_var(key) };
        }
        if env::var_os(RECORD).is_none() {
            assert_eq!(call.result, recorded.0, "{}", call.note);
            assert_eq!(call.second, recorded.1, "{}", call.note);
            assert_eq!(call.leases, recorded.2, "{}", call.note);
        }
        lines += &(serde_json::to_string(&call).unwrap() + "\n");
    }
    lines
}

#[test]
fn responses_match_the_recorded_c_responses() {
    if let Some(dir) = env::var_os(CHILD) {
        let lines = replay(Path::new(&dir));
        assert!(!lines.is_empty());
        if env::var_os(RECORD).is_some() {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../src/mcp/testdata/index_repository.jsonl");
            fs::write(path, lines).unwrap();
        }
        return;
    }
    let dir = env::temp_dir()
        .join(format!("mori-index-repository-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("cache")).unwrap();
    let dir = dir.canonicalize().unwrap();
    let test =
        concat!(module_path!(), "::responses_match_the_recorded_c_responses");
    let (_, test) = test.split_once("::").expect("a crate name");
    let mut child = Command::new(env::current_exe().unwrap());
    child
        .args(["--exact", "--nocapture", test])
        .env_clear()
        .env("HOME", dir.join("home"))
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", &dir)
        .env("CBM_CACHE_DIR", dir.join("cache"))
        .env("CBM_WORKERS", "2")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // The plain directories must not find a repository above them.
        .env("GIT_CEILING_DIRECTORIES", &dir)
        .env(CHILD, &dir);
    if env::var_os(RECORD).is_some() {
        child.env(RECORD, "1");
    }
    let output = child.output().unwrap();
    let _ = fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
