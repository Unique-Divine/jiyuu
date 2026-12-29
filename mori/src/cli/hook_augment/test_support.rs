//! Test fixtures for the hook augmenter: child processes with a scratch
//! HOME and cache, the C store and server calls the tests need, and safe
//! wrappers over the `cbm_hook_*` entry points.
//!
//! The augmenter reads HOME and CBM_CACHE_DIR through C, so a test that
//! resolves a project or arms the deadline runs its body in a child copy of
//! the test program. No test changes this process's environment.

use super::engine::OwnedServer;
use super::{CBytes, HookServer};
use crate::settings::ffi::{cbm_config_close, cbm_config_open, cbm_config_set};
use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::ptr;

const CHILD_HOME: &str = "MORI_HOOK_TEST_HOME";
const HOOK_CHILD: &str = "MORI_HOOK_TEST_RUN";
/// Printed by a hook child before it runs the hook, so the parent can tell
/// a hook run from a test program that matched no test.
pub(super) const HOOK_CHILD_MARKER: &str = "mori-hook-test-child";

/// `cbm_node_t` in store/store.h.
#[repr(C)]
struct Node {
    id: i64,
    project: *const c_char,
    label: *const c_char,
    name: *const c_char,
    qualified_name: *const c_char,
    file_path: *const c_char,
    start_line: c_int,
    end_line: c_int,
    properties_json: *const c_char,
}

/// `cbm_coverage_row_t` in store/store.h.
#[repr(C)]
struct CoverageRow {
    rel_path: *const c_char,
    kind: *const c_char,
    detail: *const c_char,
}

// Other modules declare some of these with their own names for the same C
// types.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_project_name_from_path(path: *const c_char) -> *mut c_char;
    fn cbm_store_open_path(path: *const c_char) -> *mut c_void;
    fn cbm_store_close(store: *mut c_void);
    fn cbm_store_upsert_project(
        store: *mut c_void,
        name: *const c_char,
        root: *const c_char,
    ) -> c_int;
    fn cbm_store_upsert_node(store: *mut c_void, node: *const Node) -> i64;
    fn cbm_store_upsert_file_hash(
        store: *mut c_void,
        project: *const c_char,
        rel_path: *const c_char,
        sha256: *const c_char,
        mtime_ns: i64,
        size: i64,
    ) -> c_int;
    fn cbm_store_coverage_replace(
        store: *mut c_void,
        project: *const c_char,
        rows: *const CoverageRow,
        count: c_int,
    ) -> c_int;
    fn cbm_mcp_server_store(server: *mut HookServer) -> *mut c_void;
    fn cbm_mcp_server_set_project(
        server: *mut HookServer,
        project: *const c_char,
    );
    fn cbm_mcp_handle_tool(
        server: *mut HookServer,
        tool: *const c_char,
        args: *const c_char,
    ) -> *mut c_char;
}

fn test_name() -> String {
    let thread = std::thread::current();
    thread
        .name()
        .expect("the test thread has the test's name")
        .to_owned()
}

fn scratch(name: &str) -> PathBuf {
    // Canonical, so a symlinked temp directory compares equal to the paths
    // the augmenter resolves.
    let root = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    let dir = root.join(format!(
        "mori-hook-{}-{}",
        std::process::id(),
        name.replace("::", "-")
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn child_command(name: &str) -> Command {
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args([name, "--exact", "--test-threads=1", "--nocapture"])
        .env_clear();
    child
}

/// Runs `body` in a child whose HOME is a fresh scratch directory and whose
/// CBM_CACHE_DIR is `cache` below it. `body` gets the scratch directory.
/// PATH is inherited, since some bodies run git.
pub(super) fn isolated(body: impl FnOnce(&str)) {
    if let Ok(home) = std::env::var(CHILD_HOME) {
        return body(&home);
    }
    let name = test_name();
    let home = scratch(&name);
    std::fs::create_dir(home.join("cache")).unwrap();
    let output = child_command(&name)
        .env("HOME", &home)
        .env("CBM_CACHE_DIR", home.join("cache"))
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("TMPDIR", std::env::temp_dir())
        .env(CHILD_HOME, &home)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let _ = std::fs::remove_dir_all(&home);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "the isolated body of {name} failed\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// In a child started by `spawn_hook`, runs `hook-augment` on the child's
/// stdin and exits with its status. Returns at once in the parent. A test
/// that calls `spawn_hook` calls this first.
pub(super) fn run_hook_if_child() {
    if std::env::var_os(HOOK_CHILD).is_none() {
        return;
    }
    eprintln!("{HOOK_CHILD_MARKER}");
    // SAFETY: the entry point accepts an empty argument list.
    let status = unsafe { super::cbm_cmd_hook_augment(0, ptr::null()) };
    std::process::exit(status);
}

/// Starts the calling test again as a `hook-augment` run whose environment
/// holds only `envs`. Stderr is piped.
pub(super) fn spawn_hook(envs: &[(&str, &OsStr)], stdin: Stdio) -> Child {
    let mut child = child_command(&test_name());
    child.env(HOOK_CHILD, "1");
    for (key, value) in envs {
        child.env(key, value);
    }
    child
        .stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// A fresh scratch directory for a test that only starts hook children.
/// The caller removes it.
pub(super) fn scratch_root() -> PathBuf {
    scratch(&test_name())
}

pub(super) fn cstring(text: impl AsRef<[u8]>) -> CString {
    CString::new(text.as_ref()).unwrap()
}

fn optional(text: Option<&CStr>) -> *const c_char {
    text.map_or(ptr::null(), CStr::as_ptr)
}

/// Takes an output string the augmenter allocated.
///
/// # Safety
/// `output` is null or an owned, NUL-terminated C allocation.
unsafe fn take(output: *mut c_char) -> Option<String> {
    // SAFETY: guaranteed by the caller.
    let output = unsafe { CBytes::new(output) }?;
    Some(String::from_utf8(output.bytes().to_vec()).unwrap())
}

/// `cbm_project_name_from_path(path)`.
pub(super) fn project_name(path: &str) -> String {
    let path = cstring(path);
    // SAFETY: the path is a C string and the result is an owned C string.
    unsafe { take(cbm_project_name_from_path(path.as_ptr())) }
        .expect("a project name")
}

/// Opens the store at `db_path` and runs `fill` on it.
fn with_store<T>(db_path: &Path, fill: impl FnOnce(*mut c_void) -> T) -> T {
    let path = cstring(db_path.to_str().unwrap());
    // SAFETY: the path is a C string.
    let store = unsafe { cbm_store_open_path(path.as_ptr()) };
    assert!(!store.is_null(), "open {}", db_path.display());
    let result = fill(store);
    // SAFETY: the store is open and closed once.
    unsafe { cbm_store_close(store) };
    result
}

fn upsert_project(store: *mut c_void, name: &str, root: &str) {
    let (name, root) = (cstring(name), cstring(root));
    // SAFETY: the store is open and both arguments are C strings.
    let status =
        unsafe { cbm_store_upsert_project(store, name.as_ptr(), root.as_ptr()) };
    assert_eq!(status, 0);
}

/// Records project `name` with root `root` in a new store at `db_path`.
pub(super) fn index_project(db_path: &Path, name: &str, root: &str) {
    with_store(db_path, |store| upsert_project(store, name, root));
}

/// A project whose one file has a `parse_partial` coverage row.
pub(super) fn index_partial_file(
    db_path: &Path,
    project: &str,
    root: &str,
    rel_path: &CStr,
    detail: &CStr,
) {
    with_store(db_path, |store| {
        upsert_project(store, project, root);
        let project = cstring(project);
        let row = CoverageRow {
            rel_path: rel_path.as_ptr(),
            kind: c"parse_partial".as_ptr(),
            detail: detail.as_ptr(),
        };
        // SAFETY: the store is open, every pointer is a C string and `row`
        // is one row.
        unsafe {
            assert_eq!(
                cbm_store_upsert_file_hash(
                    store,
                    project.as_ptr(),
                    rel_path.as_ptr(),
                    c"fixture".as_ptr(),
                    1,
                    32
                ),
                0
            );
            assert_eq!(
                cbm_store_coverage_replace(store, project.as_ptr(), &row, 1),
                0
            );
        }
    });
}

/// Sets `key` in the runtime config store of `cache`.
pub(super) fn config_set(cache: &str, key: &CStr, value: &CStr) -> bool {
    let cache = cstring(cache);
    // SAFETY: every argument is a C string, and the store is closed once.
    unsafe {
        let config = cbm_config_open(cache.as_ptr());
        let stored = !config.is_null()
            && cbm_config_set(config, key.as_ptr(), value.as_ptr()) == 0;
        cbm_config_close(config);
        stored
    }
}

/// An in-memory MCP server, as `cbm_mcp_server_new(NULL)` makes it.
pub(super) struct Server(OwnedServer);

impl Server {
    pub(super) fn new() -> Self {
        let server = OwnedServer::new();
        assert!(!server.get().is_null());
        Self(server)
    }

    /// The server whose session project is `project`.
    pub(super) fn with_project(project: &str) -> Self {
        let server = Self::new();
        let project = cstring(project);
        // SAFETY: the server is live and the project is a C string.
        unsafe { cbm_mcp_server_set_project(server.0.get(), project.as_ptr()) };
        server
    }

    /// The server the search tests share: `project` rooted at
    /// `/tmp/hookproj` with the function `someIndexedSymbol` in `mod.py`.
    pub(super) fn hookproj(project: &str) -> Self {
        let server = Self::with_project(project);
        // SAFETY: the server is live.
        let store = unsafe { cbm_mcp_server_store(server.0.get()) };
        assert!(!store.is_null());
        upsert_project(store, project, "/tmp/hookproj");
        let qualified = cstring(format!("{project}.mod.someIndexedSymbol"));
        let project = cstring(project);
        let node = Node {
            id: 0,
            project: project.as_ptr(),
            label: c"Function".as_ptr(),
            name: c"someIndexedSymbol".as_ptr(),
            qualified_name: qualified.as_ptr(),
            file_path: c"mod.py".as_ptr(),
            start_line: 1,
            end_line: 4,
            properties_json: ptr::null(),
        };
        // SAFETY: the store is live and the node's strings outlive the call.
        assert!(unsafe { cbm_store_upsert_node(store, &node) } > 0);
        server
    }

    /// `cbm_mcp_handle_tool(server, tool, args)`.
    pub(super) fn tool(&self, tool: &CStr, args: &str) -> String {
        let args = cstring(args);
        // SAFETY: the server is live, both arguments are C strings and the
        // reply is an owned C string.
        unsafe {
            take(cbm_mcp_handle_tool(
                self.0.get(),
                tool.as_ptr(),
                args.as_ptr(),
            ))
        }
        .expect("a tool reply")
    }

    /// `cbm_hook_augment_process(server, input)`.
    pub(super) fn process(&self, input: &str) -> Option<String> {
        let input = cstring(input);
        // SAFETY: the server is live and the input is a C string.
        unsafe {
            take(super::cbm_hook_augment_process(
                self.0.get(),
                input.as_ptr(),
            ))
        }
    }

    /// `cbm_hook_augment_process_for(server, input, forced, dialect)`.
    pub(super) fn process_for(
        &self,
        input: &str,
        forced: &CStr,
        dialect: &CStr,
    ) -> Option<String> {
        let input = cstring(input);
        // SAFETY: the server is live and every argument is a C string.
        unsafe {
            take(super::cbm_hook_augment_process_for(
                self.0.get(),
                input.as_ptr(),
                forced.as_ptr(),
                dialect.as_ptr(),
            ))
        }
    }
}

/// `cbm_hook_augment_lifecycle_json(input)`.
pub(super) fn lifecycle(input: &str) -> Option<String> {
    let input = cstring(input);
    // SAFETY: the input is a C string.
    unsafe { take(super::cbm_hook_augment_lifecycle_json(input.as_ptr())) }
}

/// `cbm_hook_augment_lifecycle_json_for(input, forced, copilot)`.
pub(super) fn lifecycle_for(
    input: &str,
    forced: &CStr,
    copilot: bool,
) -> Option<String> {
    let input = cstring(input);
    // SAFETY: both arguments are C strings.
    unsafe {
        take(super::cbm_hook_augment_lifecycle_json_for(
            input.as_ptr(),
            forced.as_ptr(),
            copilot,
        ))
    }
}

/// `cbm_hook_augment_lifecycle_json_for_dialect(input, forced, dialect)`.
pub(super) fn lifecycle_dialect(
    input: &str,
    forced: &CStr,
    dialect: &CStr,
) -> Option<String> {
    let input = cstring(input);
    // SAFETY: every argument is a C string.
    unsafe {
        take(super::cbm_hook_augment_lifecycle_json_for_dialect(
            input.as_ptr(),
            forced.as_ptr(),
            dialect.as_ptr(),
        ))
    }
}

/// `cbm_hook_augment_format_context_for_testing(envelope, token, &error)`:
/// the context and the error flag.
pub(super) fn format_context(
    envelope: &str,
    token: &CStr,
) -> (Option<String>, bool) {
    let envelope = cstring(envelope);
    let mut is_error = true;
    // SAFETY: both strings are C strings and the flag is a live bool.
    let context = unsafe {
        take(super::cbm_hook_augment_format_context_for_testing(
            envelope.as_ptr(),
            token.as_ptr(),
            &mut is_error,
        ))
    };
    (context, is_error)
}

/// `cbm_hook_augment_input_is_noop_for(input, forced, dialect)`.
pub(super) fn noop(
    input: &str,
    forced: Option<&CStr>,
    dialect: Option<&CStr>,
) -> bool {
    let input = cstring(input);
    // SAFETY: the input is a C string and the others are C strings or null.
    unsafe {
        super::cbm_hook_augment_input_is_noop_for(
            input.as_ptr(),
            optional(forced),
            optional(dialect),
        )
    }
}

/// The `hookSpecificOutput` object of a hook reply.
pub(super) fn specific(output: &str) -> serde_json::Value {
    let root: serde_json::Value = serde_json::from_str(output).unwrap();
    let specific = root["hookSpecificOutput"].clone();
    assert!(specific.is_object(), "{output}");
    specific
}

/// `hookSpecificOutput.additionalContext` of a hook reply.
pub(super) fn additional_context(output: &str) -> String {
    specific(output)["additionalContext"]
        .as_str()
        .expect("a context string")
        .to_owned()
}

/// A SessionStart or other lifecycle payload for `cwd`.
pub(super) fn event_input(event: &str, cwd: &str) -> String {
    format!(r#"{{"hook_event_name":"{event}","cwd":"{cwd}"}}"#)
}
