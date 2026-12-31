//! The routes that act on the server's own state or on one project's store:
//! RPC, repository info, the directory browser, decisions (ADRs), project
//! deletion and health.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs;
use std::io::ErrorKind;

use super::request_json::{Json, Members};
use super::{Guard, log};
use crate::decorator_tags::json::write_str;
use crate::ffi_output::{c_str, lend_mut};
use crate::ui_config::cache_or_temp_dir;
use crate::ui_handler::{
    Answer, CANNOT_OPEN_STORE, HttpError, MAX_PROJECT_NAME, PROJECT_NOT_FOUND,
    Query, QueryStore, cache_path, error_answer, valid_project,
};
use crate::ui_logs::push_escaped;

const ADR_BODY_MAX: usize = 16384;
const PATH_MAX: usize = 1023;
const BRANCH_MAX: usize = 255;
const BROWSE_ENTRIES: usize = 200;
const BROWSE_BODY_MAX: usize = 32767;
const BUSY: HttpError = HttpError(423, "project is busy; retry after indexing");

/// `cbm_project_t`
#[repr(C)]
struct NativeProject {
    name: *const c_char,
    indexed_at: *const c_char,
    root_path: *const c_char,
}

/// `cbm_adr_t`
#[repr(C)]
struct NativeAdr {
    project: *const c_char,
    content: *const c_char,
    created_at: *const c_char,
    updated_at: *const c_char,
}

/// `cbm_git_context_t`
#[repr(C)]
struct GitContext {
    flags: [bool; 4],
    input_path: *mut c_char,
    worktree_root: *mut c_char,
    git_dir: *mut c_char,
    git_common_dir: *mut c_char,
    canonical_root: *mut c_char,
    branch: *mut c_char,
    branch_slug: *mut c_char,
    head_sha: *mut c_char,
    base_sha: *mut c_char,
}

/// `cbm_watcher_project_status_t`
#[repr(C)]
struct WatchStatus {
    registered: bool,
    running: bool,
}

// The daemon application declares some of these with its own handle types.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_json_escape(
        out: *mut c_char,
        size: c_int,
        text: *const c_char,
    ) -> c_int;
    fn cbm_get_home_dir() -> *const c_char;
    fn cbm_normalize_path_sep(path: *mut c_char) -> *mut c_char;
    fn cbm_is_dir(path: *const c_char) -> bool;
    fn cbm_file_size(path: *const c_char) -> i64;
    fn cbm_git_context_resolve(
        path: *const c_char,
        out: *mut GitContext,
    ) -> c_int;
    fn cbm_git_context_free(context: *mut GitContext);
    fn cbm_store_open_path(path: *const c_char) -> *mut c_void;
    fn cbm_store_close(store: *mut c_void);
    fn cbm_store_get_project(
        store: *mut c_void,
        name: *const c_char,
        out: *mut NativeProject,
    ) -> c_int;
    fn cbm_project_free_fields(project: *mut NativeProject);
    fn cbm_store_count_nodes(store: *mut c_void, name: *const c_char) -> c_int;
    fn cbm_store_count_edges(store: *mut c_void, name: *const c_char) -> c_int;
    fn cbm_store_adr_get(
        store: *mut c_void,
        project: *const c_char,
        out: *mut NativeAdr,
    ) -> c_int;
    fn cbm_store_adr_free(adr: *mut NativeAdr);
    fn cbm_store_adr_store(
        store: *mut c_void,
        project: *const c_char,
        content: *const c_char,
    ) -> c_int;
    fn cbm_watcher_project_status(
        watcher: *mut c_void,
        project: *const c_char,
    ) -> WatchStatus;
    fn cbm_watcher_unwatch(watcher: *mut c_void, project: *const c_char);
}

/// `text` as `cbm_json_escape` writes it into a buffer of `size` bytes.
pub(super) fn escaped(text: &CStr, size: usize) -> Vec<u8> {
    let mut out = vec![0u8; size];
    // SAFETY: the buffer has `size` bytes, and the result counts the bytes
    // before the terminator.
    let length = unsafe {
        cbm_json_escape(out.as_mut_ptr().cast(), size as c_int, c_str(text))
    };
    out.truncate(length as usize);
    out
}

/// # Safety
/// `text` is NULL or a live C string.
unsafe fn copied(text: *const c_char) -> Option<CString> {
    // SAFETY: the caller supplies a C string.
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) }.to_owned())
}

/// `text` cut to `max` bytes, as `snprintf` cuts it.
pub(super) fn cut(text: &CStr, max: usize) -> CString {
    let bytes = text.to_bytes();
    CString::new(&bytes[..bytes.len().min(max)]).unwrap_or_default()
}

fn answer(result: Result<&str, HttpError>) -> Answer {
    match result {
        Ok(body) => (200, body.into()),
        Err(HttpError(status, message)) => error_answer(status, message),
    }
}

/// `<cache>/<project>.db`, or empty text for a name that is not valid.
fn database(project: &CStr) -> CString {
    if !valid_project(project) {
        return CString::default();
    }
    let cache = cache_or_temp_dir();
    let path = [cache.to_bytes(), b"/", project.to_bytes(), b".db"].concat();
    CString::new(path).unwrap_or_default()
}

fn exists(path: &CStr) -> bool {
    cache_path(path).is_some_and(|path| path.exists())
}

fn open_query(path: &CStr) -> Option<QueryStore> {
    cache_path(path)
        .filter(|path| !path.as_os_str().is_empty())
        .and_then(QueryStore::open)
}

/// A read-only open succeeds for a corrupt file too.
fn readable(store: &QueryStore) -> bool {
    store
        .snapshot(|db| {
            db.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
        })
        .is_ok()
}

struct Project {
    indexed_at: Option<CString>,
    root: Option<CString>,
}

fn project(store: &QueryStore, name: &CStr) -> Option<Project> {
    // SAFETY: zero is an empty record. The store fills it, and its strings
    // are copied before they are freed.
    unsafe {
        let mut row: NativeProject = std::mem::zeroed();
        let status = cbm_store_get_project(
            store.as_ptr(),
            c_str(name),
            lend_mut(&mut row),
        );
        let found = (status == 0).then(|| Project {
            indexed_at: copied(row.indexed_at),
            root: copied(row.root_path),
        });
        cbm_project_free_fields(&mut row);
        found
    }
}

/// The branch checked out at `root`, or empty text.
fn branch(root: &CStr) -> CString {
    // SAFETY: zero is an empty context. The resolver fills it, and the branch
    // is copied before the context is freed.
    unsafe {
        let mut context: GitContext = std::mem::zeroed();
        let status =
            cbm_git_context_resolve(c_str(root), lend_mut(&mut context));
        let branch = (status == 0).then(|| copied(context.branch)).flatten();
        cbm_git_context_free(&mut context);
        branch.unwrap_or_default()
    }
}

/// `GET /api/repo-info`. The three URL fields have been empty since the build
/// lost its libgit2 option.
pub(super) fn repo_info(query: Query<'_>) -> Answer {
    let Some(name) = query.text(b"project", MAX_PROJECT_NAME) else {
        return error_answer(400, "missing project parameter");
    };
    let path = database(&name);
    if !exists(&path) {
        return answer(Err(PROJECT_NOT_FOUND));
    }
    let Some(store) = open_query(&path) else {
        return answer(Err(CANNOT_OPEN_STORE));
    };
    let root = project(&store, &name).and_then(|project| project.root);
    drop(store);
    let root = cut(&root.unwrap_or_default(), PATH_MAX);
    let branch = if root.is_empty() {
        CString::default()
    } else {
        cut(&branch(&root), BRANCH_MAX)
    };
    let mut out = br#"{"root_path":""#.to_vec();
    out.extend(escaped(&root, 2048));
    out.extend(br#"","branch":""#);
    out.extend(escaped(&branch, 512));
    out.extend(br#"","remote_url":"","web_base":"","blob_base":""}"#);
    (200, out)
}

/// The roots the browser may start from. On Windows a drive without a
/// readable medium is left out, because browsing it would be refused.
fn roots() -> String {
    if cfg!(windows) {
        let drives: Vec<_> = (b'A'..=b'Z')
            .map(|letter| format!("{}:/", char::from(letter)))
            .filter(|root| {
                let root = CString::new(root.as_str()).unwrap_or_default();
                // SAFETY: the check reads a live C string.
                unsafe { cbm_is_dir(c_str(&root)) }
            })
            .map(|root| format!("\"{root}\""))
            .collect();
        drives.join(",")
    } else {
        "\"/\"".into()
    }
}

/// The directory above `path`. A drive root `X:/` is its own parent, as `/`
/// is: `X:` alone would name another directory.
fn parent(path: &[u8]) -> &[u8] {
    if matches!(path, [_, b':', b'/']) {
        return path;
    }
    match path.iter().rposition(|&byte| byte == b'/') {
        None | Some(0) => b"/",
        Some(slash) => &path[..slash],
    }
}

/// `GET /api/browse`: the directories under `path`, for the folder picker.
pub(super) fn browse(query: Query<'_>) -> Answer {
    let path = query.text(b"path", PATH_MAX).unwrap_or_else(|| {
        // SAFETY: the home directory is NULL or a C string, copied here.
        let home = unsafe { copied(cbm_get_home_dir()) };
        cut(&home.unwrap_or_else(|| c"/".into()), PATH_MAX)
    });
    let path = path.into_raw();
    // SAFETY: the function rewrites single bytes, so the length and the
    // terminator stay, and the string is taken back at once.
    let path = unsafe {
        cbm_normalize_path_sep(path);
        CString::from_raw(path)
    };
    let is_dir = |path: &CStr| {
        // SAFETY: the check reads a live C string.
        unsafe { cbm_is_dir(c_str(path)) }
    };
    if !is_dir(&path) {
        return error_answer(400, "not a directory");
    }
    let Some(Ok(entries)) = cache_path(&path).map(fs::read_dir) else {
        return error_answer(403, "cannot open directory");
    };
    // The path itself has never been escaped here.
    let mut out = br#"{"path":""#.to_vec();
    out.extend(path.to_bytes());
    out.extend(br#"","dirs":["#);
    let names = entries
        .map_while(Result::ok)
        .map(|entry| entry.file_name())
        .filter_map(|name| CString::new(name.as_encoded_bytes()).ok())
        .filter(|name| !name.to_bytes().starts_with(b"."))
        .filter(|name| {
            let full = [path.to_bytes(), b"/", name.to_bytes()].concat();
            CString::new(full).is_ok_and(|full| is_dir(&full))
        });
    for (index, name) in names.take(BROWSE_ENTRIES).enumerate() {
        out.extend(if index > 0 { &b",\""[..] } else { b"\"" });
        out.extend(escaped(&name, 512));
        out.push(b'"');
    }
    let parent = CString::new(parent(path.to_bytes())).unwrap_or_default();
    out.extend(br#"],"parent":""#);
    out.extend(escaped(&parent, 2048));
    out.extend(format!("\",\"roots\":[{}]}}", roots()).bytes());
    // shortcut: a longer list is cut mid-JSON as before, until the picker
    // can page.
    out.truncate(BROWSE_BODY_MAX);
    (200, out)
}

/// `GET /api/adr`
pub(super) fn adr(query: Query<'_>) -> Answer {
    let Some(name) = query.text(b"project", MAX_PROJECT_NAME) else {
        return error_answer(400, "missing project");
    };
    let none = || (200, br#"{"has_adr":false}"#.to_vec());
    let Some(store) = open_query(&database(&name)) else {
        return none();
    };
    // SAFETY: zero is an empty record. The store fills it, and its strings
    // are copied before they are freed.
    let found = unsafe {
        let mut adr: NativeAdr = std::mem::zeroed();
        let status =
            cbm_store_adr_get(store.as_ptr(), c_str(&name), lend_mut(&mut adr));
        if status != 0 {
            return none();
        }
        let found = (copied(adr.content), copied(adr.updated_at));
        cbm_store_adr_free(&mut adr);
        found
    };
    let (Some(content), updated_at) = found else {
        return none();
    };
    let mut out = br#"{"has_adr":true,"content":""#.to_vec();
    push_escaped(&mut out, content.to_bytes());
    out.extend(br#"","updated_at":""#);
    push_escaped(&mut out, updated_at.unwrap_or_default().to_bytes());
    out.extend(br#""}"#);
    (200, out)
}

/// `POST /api/adr`
pub(super) fn save_adr(guard: Option<Guard>, body: &[u8]) -> Answer {
    if body.is_empty() || body.len() > ADR_BODY_MAX {
        return error_answer(400, "invalid body");
    }
    let Some(json) = Json::parse(body) else {
        return error_answer(400, "invalid json");
    };
    let member = |name: &str| {
        let text = json.members()?.first(name)?.text()?;
        CString::new(text).ok()
    };
    let (Some(name), Some(content)) = (member("project"), member("content"))
    else {
        return error_answer(400, "missing project or content");
    };
    let Ok(_held) = Guard::hold(guard, &name) else {
        return answer(Err(BUSY));
    };
    let database = database(&name);
    // SAFETY: the strings outlive the call, and the store is open.
    let store = |store| unsafe {
        cbm_store_adr_store(store, c_str(&name), c_str(&content)) == 0
    };
    // The record has a file of its own, so an index that exists stays
    // read-only. Opening it for writing would put it into WAL mode, and the
    // next update would fail while another program reads it.
    let stored = if let Some(index) = open_query(&database).filter(readable) {
        store(index.as_ptr())
    } else {
        // SAFETY: this creates a missing index. It is closed before the
        // mutation ends.
        unsafe {
            let index = cbm_store_open_path(c_str(&database));
            if index.is_null() {
                return answer(Err(CANNOT_OPEN_STORE));
            }
            let stored = store(index);
            cbm_store_close(index);
            stored
        }
    };
    answer(if stored {
        Ok(r#"{"saved":true}"#)
    } else {
        Err(HttpError(500, "save failed"))
    })
}

/// `DELETE /api/project`
pub(super) fn delete_project(
    guard: Option<Guard>,
    watcher: *mut c_void,
    query: Query<'_>,
) -> Answer {
    let Some(name) = query.text(b"name", MAX_PROJECT_NAME) else {
        return error_answer(400, "missing name");
    };
    let database = database(&name);
    let Some(path) = cache_path(&database).filter(|_| !database.is_empty())
    else {
        return answer(Err(PROJECT_NOT_FOUND));
    };
    let Ok(_held) = Guard::hold(guard, &name) else {
        return answer(Err(BUSY));
    };
    let unwatch = || {
        if !watcher.is_null() {
            // SAFETY: the daemon keeps the watcher while the server runs.
            unsafe { cbm_watcher_unwatch(watcher, c_str(&name)) };
        }
    };
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {
            unwatch();
            return answer(Err(PROJECT_NOT_FOUND));
        }
        Err(_) => return error_answer(500, "failed to delete"),
    }
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        let _ = fs::remove_file(sidecar);
    }
    unwatch();
    log::info(c"ui.project.deleted", &[(c"name", &name)]);
    answer(Ok(r#"{"deleted":true}"#))
}

/// `GET /api/project-health`
pub(super) fn project_health(watcher: *mut c_void, query: Query<'_>) -> Answer {
    let Some(name) = query.text(b"name", MAX_PROJECT_NAME) else {
        return error_answer(400, "missing name");
    };
    let path = database(&name);
    // SAFETY: the daemon keeps the watcher while the server runs, and the
    // watcher accepts NULL.
    let watch = unsafe { cbm_watcher_project_status(watcher, c_str(&name)) };
    let mut out = format!(
        r#"{{"watch_registered":{},"watcher_running":{},"status":"#,
        watch.registered, watch.running
    )
    .into_bytes();
    let mut indexed_at = None;
    if !exists(&path) {
        out.extend(br#""missing""#);
    } else if let Some(store) = open_query(&path) {
        // SAFETY: the store is open, and the strings outlive the calls.
        let (nodes, edges, size) = unsafe {
            (
                cbm_store_count_nodes(store.as_ptr(), c_str(&name)),
                cbm_store_count_edges(store.as_ptr(), c_str(&name)),
                cbm_file_size(c_str(&path)),
            )
        };
        out.extend(
            format!(
                r#""healthy","nodes":{nodes},"edges":{edges},"size_bytes":{size}"#
            )
            .bytes(),
        );
        indexed_at =
            project(&store, &name).and_then(|project| project.indexed_at);
    } else {
        out.extend(br#""corrupt","reason":"cannot open""#);
    }
    out.extend(br#","indexed_at":"#);
    match indexed_at.filter(|text| !text.is_empty()) {
        // The JSON writer refuses text that is not UTF-8.
        Some(text) if text.to_str().is_err() => {
            return error_answer(500, "out of memory");
        }
        Some(text) => write_str(&mut out, text.to_bytes()),
        None => out.extend(b"null"),
    }
    out.push(b'}');
    (200, out)
}

/// The tools a page may call through `/rpc`. They read the graph and nothing
/// else. Index runs, deletions and ADR updates have their own routes, where
/// the daemon's mutation guard applies.
const READ_TOOLS: [&str; 12] = [
    "list_projects",
    "get_code_snippet",
    "get_graph_schema",
    "search_graph",
    "search_code",
    "trace_path",
    "trace_call_path",
    "get_architecture",
    "query_graph",
    "detect_changes",
    "check_index_coverage",
    "index_status",
];

/// `manage_adr` only reads in its modes `get`, which is the default, and
/// `sections`. A repeated or non-string mode is ambiguous and refused.
fn manage_adr_is_read(params: &Members<'_>) -> bool {
    let Some(arguments) = params.unique("arguments") else {
        return params.first("arguments").is_none();
    };
    let Some(arguments) = arguments.members() else {
        return false;
    };
    arguments.named("mode").next().is_none()
        || arguments
            .unique("mode")
            .and_then(Json::text)
            .is_some_and(|mode| mode == "get" || mode == "sections")
}

/// Whether the UI may send this request to the MCP server.
pub(super) fn rpc_is_allowed(body: &[u8], read_only: bool) -> bool {
    let allowed = || {
        let request = Json::parse(body)?.members()?;
        if request.unique("method")?.text()? != "tools/call" {
            return None;
        }
        let params = request.unique("params")?.members()?;
        let name = params.unique("name")?.text()?;
        Some(match name.as_str() {
            // A worktree diff can fetch missing objects and run clean
            // filters. The standalone server only reads the graph.
            "detect_changes" => !read_only,
            "manage_adr" => manage_adr_is_read(&params),
            name => READ_TOOLS.contains(&name),
        })
    };
    allowed().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drive_root_is_its_own_parent() {
        for (path, expected) in [
            ("/", "/"),
            ("/home", "/"),
            ("/home/a", "/home"),
            ("/home/a/", "/home/a"),
            ("D:/", "D:/"),
            ("D:/a", "D:"),
            ("name", "/"),
            ("", "/"),
        ] {
            assert_eq!(parent(path.as_bytes()), expected.as_bytes(), "{path}");
        }
    }
}
