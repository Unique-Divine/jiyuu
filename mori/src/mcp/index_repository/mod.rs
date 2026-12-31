//! Tool index_repository: build or refresh the graph of a repository.
//!
//! A server in the daemon hands the request to the daemon's jobs. The command
//! line runs a worker process. A worker, or a server inside another program,
//! runs the pipeline in this process.

mod cross_repo;
mod exports;
mod json;
pub(crate) mod native;
mod owner;
mod report;
mod supervise;
#[cfg(test)]
pub(crate) use supervise::{no_response, restart_cap};

use std::ffi::{CStr, CString, c_char, c_int, c_void};

use crate::project_response::text;
use crate::request::{Arguments, Reply, Request, boolean, serve, to_json};
use json::{Json, Object};
use native::{ERROR_CAPACITY, Host, Level, Pipeline, Policy, log};

/// The reply names every project that shares a root.
const OWNERS_CAPACITY: usize = 4096;
/// Levels of objects and arrays in the arguments, with the argument object as
/// the first. No argument of this tool has more than three. A request thread
/// has a stack of 256 KiB, and code that recurses on the depth overflows it.
const MAX_DEPTH: usize = 127;

const NO_NAME: &CStr = c"could not resolve index project name";
const ASYNC_NEEDS_DAEMON: &CStr = c"index_repository async needs the daemon-backed MCP server: this in-process server has no process that outlives the call; call without async";
const STATUS_NEEDS_DAEMON: &CStr = c"index_repository status needs the daemon-backed MCP server; this in-process server tracks no index jobs";
const WORKTREE_IGNORED: &CStr = c"repo_path is a linked git worktree and ignore_worktrees is enabled. Pass index_worktree=true to index it anyway, or run: mori config set ignore_worktrees false";
/// `CBM_MCP_INDEX_ASYNC_HINT` in mcp.h.
macro_rules! async_hint {
    () => {
        "Long indexes can exceed an MCP client's per-call deadline: retry with index_repository(repo_path=..., async: true), then poll index_repository(repo_path=..., status: true) until state is succeeded, failed or cancelled."
    };
}
use async_hint;

/// # Safety
/// The dispatcher passes its live server and a terminated string or NULL.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_mcp_index_repository(
    server: *mut c_void,
    arguments: *const c_char,
) -> *mut c_char {
    // SAFETY: The dispatcher keeps both alive for the call.
    unsafe {
        serve(server, arguments, c"index_repository failed", |request| {
            handle(request).unwrap_or_else(|error| error)
        })
    }
}

fn handle(request: &Request<'_>) -> Result<Reply, Reply> {
    let arguments = Arguments::parse(request.arguments).unwrap_or_default();
    if arguments
        .members()
        .any(|(_, value)| depth(value.get()) >= MAX_DEPTH)
    {
        return Err(Reply::error(
            c"arguments are nested too deeply: at most 127 levels",
        ));
    }
    // A value of another type is refused. Read as false, "async": "true" would
    // block for the whole index.
    let call_mode = |key| match arguments.get(key) {
        Some(value) => boolean(value)
            .ok_or_else(|| Reply::error(c"async and status must be booleans")),
        None => Ok(false),
    };
    let is_async = call_mode("async")?;
    let is_status = call_mode("status")?;
    if is_async && is_status {
        return Err(Reply::error(
            c"async and status are exclusive: start with async: true, then poll with status: true",
        ));
    }
    // SAFETY: The dispatcher keeps the server alive for the request.
    let host = unsafe { Host::read(request.server()) };
    if is_status {
        return status(request, &host, &arguments);
    }
    if is_async && !host.has_executor() {
        return Err(Reply::error(ASYNC_NEEDS_DAEMON));
    }

    // A client can name an indexed project in place of its path.
    let path = arguments
        .string("repo_path")
        .or_else(|| native::stored_root(&request.project()?))
        .ok_or_else(|| Reply::error(c"repo_path is required"))?;
    let root = locate(&host, path, ERROR_CAPACITY)
        .map_err(|error| Reply::error(&error))?;
    if host.ignores_worktrees()
        && !arguments.flag("index_worktree")
        && native::is_linked_worktree(&root)
    {
        return Err(Reply::error(WORKTREE_IGNORED));
    }

    let mode = arguments.string("mode").unwrap_or_default();
    let mut name = arguments.string("name").filter(|name| !name.is_empty());
    if mode.as_c_str() == c"cross-repo-intelligence" {
        if is_async {
            return Err(Reply::error(
                c"async is not supported for mode cross-repo-intelligence (it runs no index job)",
            ));
        }
        // This mode writes no index of the source, so the owner of the root
        // does not matter. It could be one of the targets.
        return cross_repo::link(request, &host, &arguments, &root, name);
    }
    if name.is_none() && !root.is_empty() {
        name = owner::resolve(&host, &root)
            .map_err(|error| Reply::error(&error))?;
        if let Some(owner) = &name {
            log(
                Level::Info,
                c"index.root_owner_reused",
                &[(c"root", &root), (c"project", owner)],
            );
        }
    }
    let policy = if native::worker_active() {
        trusted_policy(&arguments)
    } else {
        host.configured_policy()
    }
    .map_err(|error| Reply::error(&error))?;
    let run = Run {
        root,
        name,
        policy,
        doc_candidates: doc_candidates(&host, &arguments),
    };

    if host.has_executor() {
        return run
            .worker_arguments(&arguments)
            .and_then(|args| host.execute(&run.root, &args, is_async))
            .ok_or_else(|| {
                Reply::error(
                    c"daemon index coordinator could not start the operation",
                )
            });
    }
    let project = native::project_key(Some(&run.root), run.name.as_deref())
        .ok_or_else(|| Reply::error(NO_NAME))?;
    if native::must_supervise() {
        // The worker takes the lease, not this process: if this process dies,
        // the project stays locked until the worker is gone too.
        let args = run.worker_arguments(&arguments).ok_or_else(|| {
            Reply::error(c"failed to prepare supervised index request")
        })?;
        return Ok(supervise::run(&host, &args, &run.policy));
    }
    run.index(request, &host, &arguments, &mode, &project)
}

/// Levels of objects and arrays in valid JSON.
fn depth(json: &str) -> usize {
    let (mut level, mut deepest) = (0_usize, 0);
    let mut bytes = json.bytes();
    while let Some(byte) = bytes.next() {
        match byte {
            b'"' => {
                while let Some(byte) = bytes.next() {
                    match byte {
                        b'\\' => drop(bytes.next()),
                        b'"' => break,
                        _ => {}
                    }
                }
            }
            b'[' | b'{' => {
                level += 1;
                deepest = deepest.max(level);
            }
            b']' | b'}' => level = level.saturating_sub(1),
            _ => {}
        }
    }
    deepest
}

/// The canonical path that the client may index. A relative path starts at the
/// root of the session, never at the directory of the daemon.
fn locate(
    host: &Host,
    path: CString,
    error_capacity: usize,
) -> Result<CString, CString> {
    let mut path = native::normalize_separators(path);
    if let Some(root) = host.session_root()
        && !native::is_absolute(&path)
    {
        let root = root.to_bytes();
        let separator: &[u8] = if root.ends_with(b"/") { b"" } else { b"/" };
        let joined = [root, separator, path.to_bytes()].concat();
        path = native::normalize_separators(bounded(joined, usize::MAX));
    }
    let path = native::canonical(path);
    if !path.is_empty() {
        host.allows(&path, error_capacity)?;
    }
    Ok(path)
}

/// The running or last index job of a project.
fn status(
    request: &Request<'_>,
    host: &Host,
    arguments: &Arguments<'_>,
) -> Result<Reply, Reply> {
    if !host.has_status() {
        return Err(Reply::error(STATUS_NEEDS_DAEMON));
    }
    let project = status_project(request, host, arguments)
        .map_err(|error| Reply::error(&error))?;
    host.status(&project)
        .ok_or_else(|| Reply::error(c"index job status is unavailable"))
}

/// The name of the job that an index call with the same arguments starts.
fn status_project(
    request: &Request<'_>,
    host: &Host,
    arguments: &Arguments<'_>,
) -> Result<CString, CString> {
    let named = arguments.string("name").filter(|name| !name.is_empty());
    if let Some(name) = named {
        return native::project_key(None, Some(&name))
            .ok_or_else(|| NO_NAME.to_owned());
    }
    let Some(path) = arguments.string("repo_path") else {
        return request.project().ok_or_else(|| {
            c"status needs the repo_path (or name) the index call used"
                .to_owned()
        });
    };
    let root = locate(host, path, OWNERS_CAPACITY)?;
    let owner = if root.is_empty() {
        None
    } else {
        owner::resolve(host, &root)?
    };
    native::project_key(Some(&root), owner.as_deref())
        .ok_or_else(|| NO_NAME.to_owned())
}

/// The policy that the parent of this worker sent.
fn trusted_policy(arguments: &Arguments<'_>) -> Result<Policy, CString> {
    let members = arguments
        .get("_cbm_index_policy")
        .and_then(|value| serde_json::from_str(value.get()).ok())
        .filter(|members: &Arguments<'_>| {
            members.keys().count() == native::policy_keys().count()
        })
        .ok_or(c"missing or incomplete trusted worker policy")?;
    Policy::parse(|key| members.string(key.to_str().ok()?)).map_err(|error| {
        if error.is_empty() {
            c"invalid trusted worker policy".to_owned()
        } else {
            error
        }
    })
}

/// The choice of the caller, or else of the settings. With neither, the mode
/// of the index decides.
fn doc_candidates(host: &Host, arguments: &Arguments<'_>) -> Option<bool> {
    arguments
        .get("doc_candidates")
        .and_then(boolean)
        .or_else(|| host.doc_candidates())
}

/// One index of one root.
struct Run {
    root: CString,
    /// The name that the caller chose, or that the root already has.
    name: Option<CString>,
    policy: Policy,
    doc_candidates: Option<bool>,
}

impl Run {
    /// The arguments for a job or a worker. This request already resolved the
    /// members that it replaces, and the job must not resolve them again.
    fn worker_arguments(&self, arguments: &Arguments<'_>) -> Option<CString> {
        let mut out = Object::default();
        for (key, value) in arguments.members() {
            // async and status say how the caller waits, not what to index.
            let replaced = matches!(
                key,
                "repo_path"
                    | "_cbm_index_policy"
                    | "async"
                    | "status"
                    | "doc_candidates"
            );
            if !replaced && !(key == "name" && self.name.is_some()) {
                out.put(key, Json::Raw(value));
            }
        }
        if let Some(name) = &self.name {
            out.put("name", text(name));
        }
        out.put("repo_path", text(&self.root));
        self.put_settings(&mut out)?;
        to_json(&out)
    }

    fn put_settings(&self, out: &mut Object<'_>) -> Option<()> {
        let mut policy = Object::default();
        for (key, value) in self.policy.members()? {
            policy.put(key, value);
        }
        out.put("_cbm_index_policy", policy);
        if let Some(enabled) = self.doc_candidates {
            out.put("doc_candidates", enabled);
        }
        Some(())
    }

    /// Run the pipeline in this process.
    fn index(
        &self,
        request: &Request<'_>,
        host: &Host,
        arguments: &Arguments<'_>,
        mode: &CStr,
        project: &CStr,
    ) -> Result<Reply, Reply> {
        // Declared before the pipeline, so the pipeline is gone when the
        // lease ends.
        let _lease = request.lease(project).ok_or_else(|| {
            Reply::error(
                c"index operation blocked by another mutation for this project",
            )
        })?;
        if request.cancelled() {
            const CANCELLED: &str = concat!(
                "index operation cancelled for this request. ",
                async_hint!()
            );
            return Err(Reply::error(&crate::request::native(CANCELLED)));
        }
        let pipeline = Pipeline::new(&self.root, mode_number(mode))
            .ok_or_else(|| Reply::error(c"failed to create pipeline"))?;
        if let Some(name) = &self.name
            && !pipeline.set_project(name)
        {
            return Err(Reply::error(c"invalid project name"));
        }
        let project = pipeline.project();
        // The first index of a project keeps every core: its caller waits for
        // a graph that does not exist. Decide this before the import below can
        // create one.
        let background = arguments.flag("_cbm_background")
            && !project.is_empty()
            && native::is_servable(&project);
        let persistence = arguments.flag("persistence");
        pipeline.configure(
            background,
            persistence,
            &self.policy,
            native::publish_gate(),
            self.doc_candidates,
        );
        pipeline.set_imported(native::import_artifact(&project, &self.root));
        let was_servable = native::is_servable(&project);

        host.close_store();
        let status = host.run(&pipeline);
        native::collect_memory();
        host.close_store();

        Ok(report::Report {
            request,
            project: &project,
            root: &self.root,
            pipeline: &pipeline,
            persistence,
            was_servable,
        }
        .reply(status))
    }
}

/// `cbm_index_mode_t`.
fn mode_number(mode: &CStr) -> c_int {
    match mode.to_bytes() {
        b"fast" => 2,
        b"moderate" => 1,
        _ => 0,
    }
}

/// `text` in a C buffer of this capacity.
fn bounded(mut text: Vec<u8>, capacity: usize) -> CString {
    text.truncate(capacity - 1);
    CString::new(text).unwrap_or_default()
}

fn json_reply(body: &Object<'_>, is_error: bool) -> Reply {
    match to_json(body) {
        Some(json) if is_error => Reply::error(&json),
        Some(json) => Reply::text(&json),
        None => Reply::error(c"out of memory"),
    }
}

#[cfg(test)]
mod tests {
    use super::depth;

    #[test]
    fn depth_ignores_brackets_in_strings() {
        assert_eq!(depth("1"), 0);
        assert_eq!(depth(r#""[[[""#), 0);
        assert_eq!(depth(r#"[{"a\"[[":[1]},[]]"#), 3);
        assert_eq!(depth(r#"["\\",[[]]]"#), 3);
        assert_eq!(depth(&"[".repeat(100_000)), 100_000);
    }
}
