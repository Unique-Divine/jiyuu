//! Tool delete_project: remove a project's graph database, its ADR store and
//! its watch.

use std::ffi::{CStr, CString, c_char, c_int, c_void};

use serde::Serialize;

use crate::ffi_output::c_str;
use crate::project_response::text;
use crate::request::project::lease_refused;
use crate::request::{Reply, Request, serve, to_json};

const PATH_CAPACITY: usize = 1024;

#[derive(Serialize)]
struct Body {
    project: String,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn with_suffix(path: &CStr, suffix: &str) -> CString {
    CString::new([path.to_bytes(), suffix.as_bytes()].concat())
        .expect("neither part has a NUL")
}

/// Holds off every pipeline in this process.
struct PipelineLock;

impl PipelineLock {
    fn wait() -> Self {
        // SAFETY: C blocks until it holds the process-wide lock.
        unsafe { cbm_pipeline_lock() };
        Self
    }
}

impl Drop for PipelineLock {
    fn drop(&mut self) {
        // SAFETY: This guard holds the lock.
        unsafe { cbm_pipeline_unlock() };
    }
}

fn unlink(path: &CStr) -> bool {
    // SAFETY: C reads the terminated path.
    unsafe { cbm_unlink(c_str(path)) == 0 }
}

fn delete_companions(database: &CStr) {
    unlink(&with_suffix(database, ".shared"));
    let path = with_suffix(database, ".adr.db");
    unlink(&path);
    // SAFETY: C reads the terminated path.
    unsafe { cbm_remove_db_sidecars(c_str(&path)) };
}

/// Returns the status and, when the database could not be removed, why.
fn delete_files(project: &CStr) -> (&'static str, Option<String>) {
    let mut path = [0; PATH_CAPACITY];
    // SAFETY: C terminates the path within the array. The path is empty for a
    // name that cannot belong to a project.
    let path = unsafe {
        cbm_mcp_project_db_path(c_str(project), path.as_mut_ptr(), path.len());
        CStr::from_ptr(path.as_ptr())
    };
    if path.is_empty() {
        return ("not_found", None);
    }
    // SAFETY: The path is terminated. Mode 0 asks whether the file exists.
    if unsafe { libc::access(c_str(path), 0) } != 0 {
        // The ADR store can outlive a database that something else removed.
        delete_companions(path);
        return ("not_found", None);
    }
    let deleted = unlink(path);
    unlink(&with_suffix(path, "-wal"));
    unlink(&with_suffix(path, "-shm"));
    if deleted {
        // Only now: a project whose database stays keeps its ADR.
        delete_companions(path);
        return ("deleted", None);
    }
    // As in C, this names the last failure, which can be a missing -shm file.
    let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    // SAFETY: strerror returns a terminated string that is copied here.
    let error = unsafe { text(CStr::from_ptr(libc::strerror(code))) };
    ("delete_failed", Some(error))
}

fn delete(request: &Request<'_>) -> Reply {
    let Some(project) = request.project() else {
        return Reply::error(c"project is required");
    };
    let Some(lease) = request.lease(&project) else {
        return lease_refused();
    };
    // SAFETY: The dispatcher owns the server, and no store is borrowed.
    unsafe {
        cbm_mcp_release_project_store(request.server(), c_str(&project));
    }
    let running = PipelineLock::wait();
    let (status, error) = delete_files(&project);
    drop(running);
    // SAFETY: As above. The second call returns freed pages to the system.
    unsafe {
        cbm_mcp_unwatch_project(request.server(), c_str(&project));
        cbm_mem_collect();
    }
    drop(lease);

    let body = to_json(&Body {
        project: text(&project),
        status,
        error,
    })
    .expect("the reply has only strings");
    if status == "deleted" {
        Reply::text(&body)
    } else {
        Reply::error(&body)
    }
}

/// # Safety
/// The dispatcher passes its live server and a terminated argument string.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_mcp_delete_project(
    server: *mut c_void,
    arguments: *const c_char,
) -> *mut c_char {
    // SAFETY: The dispatcher keeps both alive for this call.
    unsafe { serve(server, arguments, c"delete_project failed", delete) }
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_mcp_project_db_path(
        project: *const c_char,
        path: *mut c_char,
        capacity: usize,
    ) -> *const c_char;
    fn cbm_mcp_release_project_store(
        server: *mut c_void,
        project: *const c_char,
    );
    fn cbm_mcp_unwatch_project(server: *mut c_void, project: *const c_char);
    fn cbm_mem_collect();
    fn cbm_pipeline_lock();
    fn cbm_pipeline_unlock();
    fn cbm_remove_db_sidecars(path: *const c_char) -> c_int;
    fn cbm_unlink(path: *const c_char) -> c_int;
}
