//! Replays recorded calls of check_index_coverage, index_status,
//! delete_project, manage_adr and ingest_traces. The C handlers wrote the
//! responses in `testdata/project_tools.jsonl`.
//!
//! Each line is one scenario: a cache directory, the state of the server and
//! the calls to make in order. `events` and `state` record what the calls did
//! to the files, so they pin the order of the lease, the writer and the
//! watcher. To add a scenario, append a line without results and run this test
//! with `MORI_RECORD_RESPONSES=1`, which rewrites every result in the file.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};
use std::{env, fs, ptr, thread};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::hook_augment::HookServer;

const SCENARIOS: &str = include_str!("testdata/project_tools.jsonl");
const GRAPHS: &str = include_str!("testdata/project_tools.sql");
/// The replay runs alone in a child process, because the server reads the
/// cache directory from the environment.
const CHILD: &str = "MORI_REPLAY_DIR";
const RECORD: &str = "MORI_RECORD_RESPONSES";
/// A longer response is recorded by its size and digest.
const MAX_RECORDED: usize = 6_000;
/// The stack of a daemon request thread.
const REQUEST_STACK: usize = 256 * 1024;

type Begin = unsafe extern "C" fn(*mut c_void, *const c_char) -> bool;
type End = unsafe extern "C" fn(*mut c_void, *const c_char);

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_project_name_from_path(path: *const c_char) -> *mut c_char;
    fn cbm_mcp_server_new(store_path: *const c_char) -> *mut HookServer;
    fn cbm_mcp_server_free(server: *mut HookServer);
    fn cbm_mcp_server_store(server: *mut HookServer) -> *mut c_void;
    fn cbm_mcp_server_has_cached_store(server: *mut HookServer) -> bool;
    fn cbm_mcp_server_set_project(
        server: *mut HookServer,
        project: *const c_char,
    );
    fn cbm_mcp_server_set_watcher(server: *mut HookServer, watcher: *mut c_void);
    fn cbm_mcp_server_set_watch_status_provider(
        server: *mut HookServer,
        provider: unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            *mut NativeWatch,
        ),
        context: *mut c_void,
    );
    fn cbm_mcp_server_set_project_mutation_guard(
        server: *mut HookServer,
        begin: Begin,
        end: End,
        context: *mut c_void,
    );
    fn cbm_mcp_server_set_project_mutation_try_guard(
        server: *mut HookServer,
        begin: Begin,
    );
    fn cbm_mcp_server_request_scope_begin(server: *mut HookServer) -> bool;
    fn cbm_mcp_server_cancel_active(server: *mut c_void) -> bool;
    fn cbm_mcp_handle_tool(
        server: *mut HookServer,
        tool: *const c_char,
        arguments: *const c_char,
    ) -> *mut c_char;
    fn cbm_pipeline_lock();
    fn cbm_pipeline_unlock();
    fn cbm_store_open_path(path: *const c_char) -> *mut c_void;
    fn cbm_store_open_memory() -> *mut c_void;
    fn cbm_store_get_db(store: *mut c_void) -> *mut rusqlite::ffi::sqlite3;
    fn cbm_store_close(store: *mut c_void);
    fn cbm_watcher_new(
        store: *mut c_void,
        index: unsafe extern "C" fn(
            *const c_char,
            *const c_char,
            *mut c_void,
        ) -> c_int,
        context: *mut c_void,
    ) -> *mut c_void;
    fn cbm_watcher_free(watcher: *mut c_void);
    fn cbm_watcher_watch(
        watcher: *mut c_void,
        project: *const c_char,
        root: *const c_char,
    ) -> bool;
    fn cbm_watcher_watch_count(watcher: *mut c_void) -> c_int;
}

#[derive(Deserialize, Serialize)]
struct Scenario {
    name: String,
    cache: Cache,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    guard: Option<Guard>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    watch: Option<Watch>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    cancelled: bool,
    /// The cache directory refuses changes during the calls.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    readonly: bool,
    /// What `adr.md` of the project "legacy" is a link to during the calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    adr_link: Option<String>,
    steps: Vec<Step>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    events: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    state: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct Step {
    tool: String,
    args: String,
    #[serde(default)]
    result: String,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Cache {
    /// Every graph in the SQL file.
    Graphs,
    /// One graph and one corrupt file.
    Broken,
    Empty,
    /// An in-memory store that has the project.
    Embedded,
    /// An in-memory store that lacks the project.
    Unindexed,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Guard {
    Allow,
    Deny,
    /// The blocking lease is granted and the nonblocking one refused.
    DenyTry,
    /// The server has no nonblocking lease.
    NoTry,
    /// The request is cancelled while it waits for the lease.
    Cancel,
}

#[derive(Clone, Deserialize, Serialize)]
struct Watch {
    watched: bool,
    reason: Option<String>,
    strategy: Option<String>,
    poll_interval_ms: c_int,
    last_scan_unix_s: i64,
}

/// `cbm_mcp_watch_status_t`.
#[repr(C)]
struct NativeWatch {
    watched: bool,
    reason: *const c_char,
    strategy: *const c_char,
    poll_interval_ms: c_int,
    last_scan_unix_s: i64,
    index_failures: c_int,
}

struct Observer {
    guard: Guard,
    server: *mut HookServer,
    watcher: *mut c_void,
    cache: PathBuf,
    events: Vec<String>,
}

impl Observer {
    unsafe fn note(&mut self, event: &str, project: *const c_char) {
        // SAFETY: The server and the watcher are live during a tool call, and
        // C lends the project name.
        let (project, cached, watched) = unsafe {
            (
                CStr::from_ptr(project).to_str().unwrap(),
                cbm_mcp_server_has_cached_store(self.server),
                cbm_watcher_watch_count(self.watcher),
            )
        };
        let files = files(&self.cache)
            .into_iter()
            .filter(|name| name.starts_with(project))
            .collect::<Vec<_>>()
            .join(" ");
        self.events.push(format!(
            "{event} {project} cached={cached} watched={watched} [{files}]"
        ));
    }
}

unsafe extern "C" fn begin(
    context: *mut c_void,
    project: *const c_char,
) -> bool {
    // SAFETY: The replay owns the observer and calls one tool at a time.
    unsafe {
        let observer = &mut *context.cast::<Observer>();
        observer.note("begin", project);
        if matches!(observer.guard, Guard::Cancel) {
            assert!(cbm_mcp_server_cancel_active(observer.server.cast()));
        }
        !matches!(observer.guard, Guard::Deny)
    }
}

unsafe extern "C" fn try_begin(
    context: *mut c_void,
    project: *const c_char,
) -> bool {
    // SAFETY: As in begin.
    unsafe {
        let observer = &mut *context.cast::<Observer>();
        observer.note("try", project);
        if matches!(observer.guard, Guard::Cancel) {
            assert!(cbm_mcp_server_cancel_active(observer.server.cast()));
        }
        !matches!(observer.guard, Guard::Deny | Guard::DenyTry)
    }
}

unsafe extern "C" fn end(context: *mut c_void, project: *const c_char) {
    // SAFETY: As in begin.
    unsafe { (*context.cast::<Observer>()).note("end", project) };
}

struct WatchStrings {
    watch: Watch,
    reason: Option<CString>,
    strategy: Option<CString>,
}

unsafe extern "C" fn watch_status(
    context: *mut c_void,
    project: *const c_char,
    out: *mut NativeWatch,
) {
    let text = |value: &Option<CString>| {
        value.as_deref().map_or(ptr::null(), CStr::as_ptr)
    };
    // SAFETY: The replay owns the context, and C supplies the output.
    unsafe {
        assert!(!CStr::from_ptr(project).is_empty());
        let status = &*context.cast::<WatchStrings>();
        out.write(NativeWatch {
            watched: status.watch.watched,
            reason: text(&status.reason),
            strategy: text(&status.strategy),
            poll_interval_ms: status.watch.poll_interval_ms,
            last_scan_unix_s: status.watch.last_scan_unix_s,
            index_failures: 0,
        });
    }
}

unsafe extern "C" fn index_nothing(
    _: *const c_char,
    _: *const c_char,
    _: *mut c_void,
) -> c_int {
    0
}

/// The names in a directory. A quarantined database has a random suffix.
fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .map(|name| match name.split_once(".corrupt.") {
            Some((name, _)) => format!("{name}.corrupt"),
            None => name,
        })
        .collect();
    names.sort();
    names
}

fn rows(path: &Path, sql: &str) -> Vec<String> {
    let Ok(db) = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        return Vec::new();
    };
    let Ok(mut query) = db.prepare(sql) else {
        return Vec::new();
    };
    query
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// What the calls left in the cache directory.
fn state(cache: &Path) -> Vec<String> {
    let names = files(cache);
    let mut state = vec![names.join(" ")];
    for name in names.iter().filter(|name| name.ends_with(".db")) {
        let path = cache.join(name);
        let mut found = if name.ends_with(".adr.db") {
            rows(
                &path,
                "SELECT json_array(project,summary) FROM project_summaries
                 ORDER BY project",
            )
        } else {
            rows(
                &path,
                "SELECT json_array(caller_qn,callee_qn,label,count)
                 FROM observed_calls ORDER BY 1",
            )
        };
        found.extend(rows(
            &path,
            "SELECT json_array(path_json,label,count) FROM observed_paths
             ORDER BY 1",
        ));
        state.extend(found.iter().map(|row| format!("{name} {}", short(row))));
    }
    state
}

/// Fill a store made by C with one section of the SQL file.
///
/// # Safety
/// `store` is a live store.
unsafe fn fill(store: *mut c_void, sql: &str) {
    // SAFETY: The connection stays open while the store lives, and rusqlite
    // does not close a borrowed handle.
    let db = unsafe { Connection::from_handle(cbm_store_get_db(store)) }
        .expect("borrow the store's connection");
    db.execute_batch(sql).expect("fill the graph");
}

fn create(path: &Path, sql: &str) {
    let path = CString::new(path.to_str().expect("UTF-8 path")).unwrap();
    // SAFETY: The path is terminated, and the store is closed once.
    unsafe {
        let store = cbm_store_open_path(path.as_ptr());
        assert!(!store.is_null(), "open {path:?}");
        fill(store, sql);
        cbm_store_close(store);
    }
}

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .envs([
            ("GIT_AUTHOR_DATE", "2026-01-02T03:04:05Z"),
            ("GIT_COMMITTER_DATE", "2026-01-02T03:04:05Z"),
            ("GIT_AUTHOR_NAME", "mori"),
            ("GIT_AUTHOR_EMAIL", "mori@example.com"),
            ("GIT_COMMITTER_NAME", "mori"),
            ("GIT_COMMITTER_EMAIL", "mori@example.com"),
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// The checkouts that the projects of the SQL file name as their roots.
/// Returns the commit of both repositories.
fn checkouts(dir: &Path) -> String {
    // The SQL file holds the SHA-256, the size and this time of some files.
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let write = |path: PathBuf, text: &str, modified: SystemTime| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(modified).unwrap();
    };
    let later = modified + Duration::from_secs(5);
    let mut head = String::new();
    for name in ["clean", "dirty"] {
        let root = dir.join(name);
        fs::create_dir_all(&root).unwrap();
        for file in ["same.rs", "edited.rs", "nohash.rs", "badhash.rs"] {
            write(root.join("src").join(file), "alpha\n", modified);
        }
        for file in ["touched.rs", "both.rs", "stale_nohash.rs"] {
            write(root.join("src").join(file), "alpha\n", later);
        }
        write(root.join("src/größe.rs"), "alpha\n", modified);
        write(root.join("src/untracked.rs"), "alpha\n", modified);
        for index in 0..20 {
            write(root.join(format!("many/{index:02}.txt")), "x\n", modified);
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", root.join("src/escape.rs"))
            .unwrap();
        git(&root, &["init", "-q", "-b", "feature/One+Two"]);
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "first"]);
        head = git(&root, &["rev-parse", "HEAD"]);
    }
    let dirty = dir.join("dirty");
    for index in 0..18 {
        // Another size: git may trust equal size and time.
        write(dirty.join(format!("many/{index:02}.txt")), "yy\n", modified);
        write(dirty.join(format!("new/{index:02} é.txt")), "y\n", modified);
    }
    git(&dirty, &["mv", "many/19.txt", "many/moved.txt"]);
    write(dir.join("untracked/a.rs"), "alpha\n", modified);
    git(&dir.join("untracked"), &["init", "-q", "-b", "main"]);
    write(
        dir.join("legacy/.codebase-memory/adr.md"),
        "# Old\r\n\r\n## STACK\nRust\n",
        modified,
    );
    write(dir.join("blank/.codebase-memory/adr.md"), "", modified);
    fs::create_dir_all(dir.join("plain")).unwrap();
    head
}

/// The SQL of each graph, by the name in its `-- graph: NAME` line.
fn graphs(sql: &str) -> BTreeMap<&str, &str> {
    sql.split("-- graph: ")
        .skip(1)
        .map(|section| section.split_once('\n').expect("a section body"))
        .collect()
}

/// Arguments too large for the data file have a name there.
fn expand(args: &str) -> String {
    let depth = 100_000;
    let deep = "[".repeat(depth) + &"]".repeat(depth);
    let pair = r#"{"caller":"app.main","callee":"app.run"}"#;
    let chain = vec![r#""app.main""#; 257].join(",");
    args.replace(r#""@DEEP""#, &deep)
        .replace(r#""@TRACES_10001""#, &vec![pair; 10_001].join(","))
        .replace(r#""@HOPS_257""#, &chain)
        .replace(r#""@HOPS_256""#, &chain[r#""app.main","#.len()..])
        .replace("@CHARS_4095", &"p".repeat(4_095))
        .replace("@CHARS_4096", &"p".repeat(4_096))
        .replace("@CHARS_9000", &"c".repeat(9_000))
}

fn call(server: *mut HookServer, step: &Step, dir: &Path) -> String {
    let tool = CString::new(step.tool.as_str()).unwrap();
    let args = expand(&step.args).replace("{DIR}", dir.to_str().unwrap());
    let args = CString::new(args).unwrap();
    // SAFETY: The server is live and returns one malloc'd reply.
    let reply = unsafe {
        let reply = cbm_mcp_handle_tool(server, tool.as_ptr(), args.as_ptr());
        assert!(!reply.is_null(), "{} {}", step.tool, step.args);
        let text = CStr::from_ptr(reply).to_str().unwrap().to_owned();
        libc::free(reply.cast());
        text
    };
    let reply = reply.replace(dir.to_str().unwrap(), "{DIR}");
    let reply = reply.replace(&project_name(dir), "{NAME}");
    short(&without_generation(&sorted_projects(&reply)))
}

/// C lists the projects in directory order, which the filesystem chooses.
fn sorted_projects(reply: &str) -> String {
    let mut parts = reply.split("available_projects");
    let mut sorted = parts.next().unwrap().to_owned();
    for part in parts {
        sorted.push_str("available_projects");
        let list = part.split_once('[').and_then(|(before, rest)| {
            rest.split_once(']')
                .map(|(names, after)| (before, names, after))
        });
        let Some((before, names, after)) = list else {
            sorted.push_str(part);
            continue;
        };
        let mut names: Vec<_> = names.split(',').collect();
        names.sort_unstable();
        write!(sorted, "{before}[{}]{after}", names.join(",")).unwrap();
    }
    sorted
}

/// The project name that C derives from a path.
fn project_name(path: &Path) -> String {
    let path = CString::new(path.to_str().unwrap()).unwrap();
    // SAFETY: C reads the path and returns one malloc'd name.
    unsafe {
        let name = cbm_project_name_from_path(path.as_ptr());
        let text = CStr::from_ptr(name).to_str().unwrap().to_owned();
        libc::free(name.cast());
        text
    }
}

/// The store generation starts with a random database ID.
fn without_generation(reply: &str) -> String {
    const KEY: &str = "store_generation";
    let mut parts = reply.split(KEY);
    let mut stable = parts.next().unwrap().to_owned();
    for part in parts {
        stable.push_str(KEY);
        let start = part.find(char::is_alphanumeric).unwrap();
        let length = part[start..]
            .find(|c: char| !c.is_alphanumeric())
            .unwrap_or(part.len() - start);
        if part[start..].starts_with('u') && part[start..][..length].len() > 8 {
            stable.push_str(&part[..start]);
            stable.push_str("GENERATION");
            stable.push_str(&part[start + length..]);
        } else {
            stable.push_str(part);
        }
    }
    stable
}

fn short(text: &str) -> String {
    if text.len() <= MAX_RECORDED {
        return text.to_owned();
    }
    let mut summary = format!("{} bytes, sha256 ", text.len());
    for byte in Sha256::digest(text) {
        write!(summary, "{byte:02x}").unwrap();
    }
    summary
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
    }
}

fn set_readonly(dir: &Path, readonly: bool) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if readonly { 0o555 } else { 0o755 };
        fs::set_permissions(dir, fs::Permissions::from_mode(mode)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = (dir, readonly);
}

/// Make the calls of one scenario and return it with its results.
fn run(dir: &Path, index: usize, app: &str, mut next: Scenario) -> Scenario {
    let cache = dir.join(format!("cache-{index}"));
    let (source, embedded) = match next.cache {
        Cache::Graphs => ("graphs", None),
        Cache::Broken => ("broken", None),
        Cache::Empty => ("empty", None),
        Cache::Embedded => ("empty", Some(c"app")),
        Cache::Unindexed => ("empty", Some(c"missing")),
    };
    copy(&dir.join(source), &cache);
    let adr = dir.join("legacy/.codebase-memory/adr.md");
    let aside = dir.join("adr.md");
    if let Some(target) = &next.adr_link {
        fs::rename(&adr, &aside).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, &adr).unwrap();
        #[cfg(not(unix))]
        let _ = target;
    }
    let native = |text: &Option<String>| {
        text.as_deref().map(|text| CString::new(text).unwrap())
    };
    let mut watch = next.watch.clone().map(|watch| WatchStrings {
        reason: native(&watch.reason),
        strategy: native(&watch.strategy),
        watch,
    });
    // SAFETY: This child process runs one test, and no server thread is alive
    // between two scenarios.
    unsafe { env::set_var("CBM_CACHE_DIR", &cache) };
    set_readonly(&cache, next.readonly);
    // SAFETY: This function owns the server, its watcher and the contexts of
    // both callbacks, and frees the server first.
    unsafe {
        let server = cbm_mcp_server_new(ptr::null());
        let watched = cbm_store_open_memory();
        let watcher = cbm_watcher_new(watched, index_nothing, ptr::null_mut());
        assert!(!server.is_null() && !watcher.is_null());
        let root = CString::new(dir.join("clean").to_str().unwrap()).unwrap();
        assert!(cbm_watcher_watch(watcher, c"app".as_ptr(), root.as_ptr()));
        cbm_mcp_server_set_watcher(server, watcher);
        let mut observer = Observer {
            guard: next.guard.unwrap_or(Guard::Allow),
            server,
            watcher,
            cache: cache.clone(),
            events: Vec::new(),
        };
        let context = (&raw mut observer).cast();
        if let Some(guard) = next.guard {
            cbm_mcp_server_set_project_mutation_guard(
                server, begin, end, context,
            );
            if !matches!(guard, Guard::NoTry) {
                cbm_mcp_server_set_project_mutation_try_guard(server, try_begin);
            }
        }
        if let Some(watch) = &mut watch {
            cbm_mcp_server_set_watch_status_provider(
                server,
                watch_status,
                (&raw mut *watch).cast(),
            );
        }
        if let Some(project) = embedded {
            fill(cbm_mcp_server_store(server), app);
            cbm_mcp_server_set_project(server, project.as_ptr());
        }
        assert!(cbm_mcp_server_request_scope_begin(server));
        if next.cancelled {
            assert!(cbm_mcp_server_cancel_active(server.cast()));
        }
        for step in &mut next.steps {
            step.result = call(server, step, dir);
        }
        cbm_mcp_server_free(server);
        let name = project_name(dir);
        next.events = observer
            .events
            .iter()
            .map(|event| event.replace(&name, "{NAME}"))
            .collect();
        // Without a lease there is no event to show the watch list.
        next.state =
            vec![format!("watched={}", cbm_watcher_watch_count(watcher))];
        cbm_watcher_free(watcher);
        cbm_store_close(watched);
    }
    set_readonly(&cache, false);
    if next.adr_link.is_some() {
        #[cfg(unix)]
        fs::remove_file(&adr).unwrap();
        fs::rename(&aside, &adr).unwrap();
    }
    next.state.extend(state(&cache));
    fs::remove_dir_all(&cache).unwrap();
    next
}

fn replay(dir: &Path) -> Vec<Scenario> {
    let head = checkouts(dir);
    let sql = GRAPHS
        .replace("{DIR}", dir.to_str().unwrap())
        .replace("{HEAD}", &head);
    let graphs = graphs(&sql);
    for (name, sql) in &graphs {
        create(&dir.join(format!("graphs/{name}.db")), sql);
    }
    create(&dir.join("broken/app.db"), graphs["app"]);
    fs::write(dir.join("broken/broken.db"), "not a database ".repeat(600))
        .unwrap();

    let mut different = String::new();
    let scenarios = SCENARIOS
        .lines()
        .enumerate()
        .map(|(index, line)| {
            let wanted: serde_json::Value = serde_json::from_str(line).unwrap();
            let next = serde_json::from_str(line).unwrap();
            let next = run(dir, index, graphs["app"], next);
            let found = serde_json::to_value(&next).unwrap();
            if found != wanted {
                writeln!(different, "recorded {wanted}\nreturned {found}\n")
                    .unwrap();
            }
            next
        })
        .collect();
    assert!(
        env::var_os(RECORD).is_some() || different.is_empty(),
        "replies differ from the recorded C replies:\n{different}"
    );
    scenarios
}

/// delete_project removes no file while a pipeline runs.
fn delete_waits_for_a_running_pipeline(dir: &Path) {
    let cache = dir.join("cache-lock");
    copy(&dir.join("graphs"), &cache);
    // SAFETY: No server thread is alive yet.
    unsafe { env::set_var("CBM_CACHE_DIR", &cache) };
    // SAFETY: This thread takes and releases the lock.
    unsafe { cbm_pipeline_lock() };
    let step = Step {
        tool: "delete_project".to_owned(),
        args: r#"{"project":"app"}"#.to_owned(),
        result: String::new(),
    };
    let base = dir.to_owned();
    let request = thread::spawn(move || {
        // SAFETY: The thread owns its server.
        unsafe {
            let server = cbm_mcp_server_new(ptr::null());
            let reply = call(server, &step, &base);
            cbm_mcp_server_free(server);
            reply
        }
    });
    thread::sleep(Duration::from_millis(200));
    let kept = cache.join("app.db").exists() && !request.is_finished();
    // SAFETY: As above.
    unsafe { cbm_pipeline_unlock() };
    let reply = request.join().unwrap();
    assert!(kept, "delete_project did not wait: {reply}");
    assert!(reply.contains("deleted"), "{reply}");
    assert!(!cache.join("app.db").exists());
    fs::remove_dir_all(&cache).unwrap();
}

#[test]
fn responses_match_the_recorded_c_responses() {
    if let Some(dir) = env::var_os(CHILD) {
        let dir = PathBuf::from(dir);
        // A read of /dev/zero without a bound fails here, not on the machine.
        #[cfg(target_os = "linux")]
        // SAFETY: The call only reads the limit.
        unsafe {
            let limit = libc::rlimit {
                rlim_cur: 4 << 30,
                rlim_max: 4 << 30,
            };
            assert_eq!(libc::setrlimit(libc::RLIMIT_AS, &limit), 0);
        }
        thread::Builder::new()
            .stack_size(REQUEST_STACK)
            .spawn(move || {
                let scenarios = replay(&dir);
                assert!(!scenarios.is_empty());
                if env::var_os(RECORD).is_some() {
                    let lines: String = scenarios
                        .iter()
                        .map(|next| serde_json::to_string(next).unwrap() + "\n")
                        .collect();
                    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                        .join("../src/mcp/testdata/project_tools.jsonl");
                    fs::write(path, lines).unwrap();
                }
                delete_waits_for_a_running_pipeline(&dir);
            })
            .unwrap()
            .join()
            .unwrap();
        return;
    }
    let dir = env::temp_dir()
        .join(format!("mori-project-tools-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    for cache in ["graphs", "broken", "empty"] {
        fs::create_dir_all(dir.join(cache)).unwrap();
    }
    let dir = fs::canonicalize(&dir).unwrap();
    let test =
        concat!(module_path!(), "::responses_match_the_recorded_c_responses");
    let (_, test) = test.split_once("::").expect("a crate name");
    let mut child = Command::new(env::current_exe().unwrap());
    child
        .args(["--exact", "--nocapture", test])
        .env_clear()
        .env("HOME", &dir)
        .env("TMPDIR", &dir)
        .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(CHILD, &dir);
    if let Some(record) = env::var_os(RECORD) {
        child.env(RECORD, record);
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
