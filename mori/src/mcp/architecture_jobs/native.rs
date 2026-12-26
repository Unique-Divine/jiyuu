//! Store access and the C ownership boundary for asynchronous projections.
use super::{Analysis, Jobs, Key, Snapshot, envelope};
use crate::ffi_output::{c_str, lend, written};
use rusqlite::ffi;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::{self, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};

type Text = *const c_char;
type Store = *mut c_void;
const OTHER: c_int = 0;

#[derive(Default)]
#[repr(C)]
struct Project {
    name: Text,
    indexed_at: Text,
    root_path: Text,
}

#[derive(Default)]
#[repr(C)]
struct Info {
    regular: bool,
    directory: bool,
    symlink: bool,
    size: i64,
    mtime: i64,
}

#[repr(C)]
struct Options {
    limits: [c_int; 9],
    entry: i64,
    target: i64,
    evidence: bool,
    deadline: u64,
    cancel: unsafe extern "C" fn(*mut c_void) -> bool,
    context: *mut c_void,
}

pub(super) fn stack_size() -> usize {
    // SAFETY: The native policy takes no arguments and returns a byte count.
    unsafe { cbm_thread_default_stack_size() }
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_thread_default_stack_size() -> usize;
    fn cbm_store_db_path(store: Store) -> Text;
    fn cbm_store_get_db(store: Store) -> *mut ffi::sqlite3;
    fn cbm_store_get_project(
        store: Store,
        project: Text,
        out: *mut Project,
    ) -> c_int;
    fn cbm_project_free_fields(project: *mut Project);
    fn cbm_store_generation(store: Store, out: *mut c_char, n: usize) -> c_int;
    fn cbm_store_open_path_query(path: Text) -> Store;
    fn cbm_store_close(store: Store);
    fn cbm_store_architecture_projection(
        store: Store,
        project: Text,
        options: *const Options,
        out: *mut *mut c_char,
    ) -> c_int;
    fn cbm_now_ms() -> u64;
    fn cbm_mem_class_flush_thread();
    fn cbm_alloc(class: c_int, size: usize) -> *mut c_void;
    fn cbm_free(class: c_int, allocation: *mut c_void);
    fn cbm_path_info_utf8(path: Text, out: *mut Info) -> c_int;
}

pub(super) fn now() -> u64 {
    // SAFETY: The clock takes no arguments.
    unsafe { cbm_now_ms() }
}

pub(super) fn flush() {
    // SAFETY: Called by the worker for its own thread-local counters.
    unsafe { cbm_mem_class_flush_thread() }
}

fn stamp(path: &CStr) -> Option<String> {
    if path.to_bytes().len() + 4 >= 4096 {
        return None;
    }
    let wal = CString::new([path.to_bytes(), b"-wal"].concat()).ok()?;
    let mut db = Info::default();
    let mut side = Info::default();
    // SAFETY: Both terminated paths and output structures live through the lookups.
    let status = unsafe {
        if cbm_path_info_utf8(c_str(path), &mut db) != 0 || !db.regular {
            return None;
        }
        cbm_path_info_utf8(c_str(&wal), &mut side)
    };
    matches!(status, 0 | -2).then(|| {
        format!(
            "{}:{}:{status}:{}:{}",
            db.size, db.mtime, side.size, side.mtime
        )
    })
}

unsafe fn indexed(store: Store, project: Text) -> Option<CString> {
    let mut row = Project::default();
    // SAFETY: The store lends an owned metadata row. Copy the timestamp before releasing it.
    unsafe {
        let ok = cbm_store_get_project(store, project, &mut row) == 0;
        let value = ok.then(|| {
            crate::request::optional(row.indexed_at)
                .unwrap_or(c"")
                .to_owned()
        });
        cbm_project_free_fields(&mut row);
        value
    }
}

unsafe fn generation(store: Store) -> Option<CString> {
    let mut buf = [0; 64];
    // SAFETY: Store is open and writes at most the supplied buffer size.
    unsafe {
        if cbm_store_generation(store, buf.as_mut_ptr(), buf.len()) != 0 {
            return None;
        }
        Some(CStr::from_ptr(buf.as_ptr()).to_owned())
    }
}

unsafe extern "C" fn cancelled(context: *mut c_void) -> bool {
    // SAFETY: The worker keeps the shared cancellation flag alive for this callback.
    unsafe { &*context.cast::<AtomicBool>() }.load(Ordering::SeqCst)
}

pub(super) fn project(s: &Snapshot, stop: &AtomicBool) -> Analysis {
    let deadline = now() + 5000;
    let k = &s.key;
    if stamp(&k.path).as_ref() != Some(&s.stamp) {
        return Err(
            "The index changed before analysis. Request the current generation.",
        );
    }
    // SAFETY: This worker exclusively owns the connection and releases its projection before closing it.
    let result = unsafe {
        let store = cbm_store_open_path_query(c_str(&k.path));
        if store.is_null() {
            return Err("Could not open a read-only index snapshot.");
        }
        let db = cbm_store_get_db(store);
        ffi::sqlite3_busy_timeout(db, 100);
        let project = c_str(&k.project);
        let result = if ffi::sqlite3_exec(
            db,
            c"BEGIN".as_ptr(),
            None,
            null_mut(),
            null_mut(),
        ) != 0
            || generation(store).as_ref() != Some(&s.db_generation)
            || indexed(store, project).as_ref() != Some(&s.indexed_at)
        {
            Err("The project generation is no longer available.")
        } else {
            let options = Options {
                limits: [0; 9],
                entry: k.entry,
                target: k.target,
                evidence: k.evidence,
                deadline,
                cancel: cancelled,
                context: ptr::from_ref(stop).cast_mut().cast(),
            };
            let mut out = null_mut();
            let rc = cbm_store_architecture_projection(
                store,
                project,
                lend(&options),
                &mut out,
            );
            let result = if rc != 0 || out.is_null() {
                Err(
                    "Architecture analysis was interrupted or could not read the index.",
                )
            } else {
                let bytes = CStr::from_ptr(out).to_bytes();
                if bytes.len() > 8 * 1024 * 1024 {
                    Err("Architecture output exceeded the response budget.")
                } else {
                    Ok(bytes.to_vec())
                }
            };
            cbm_free(OTHER, out.cast());
            result
        };
        ffi::sqlite3_exec(
            db,
            c"ROLLBACK".as_ptr(),
            None,
            null_mut(),
            null_mut(),
        );
        cbm_store_close(store);
        result
    };
    if stamp(&k.path).as_ref() != Some(&s.stamp) {
        return Err(
            "The index changed during analysis. Request the current generation.",
        );
    }
    result
}

#[unsafe(no_mangle)]
extern "C" fn cbm_architecture_jobs_new() -> *mut Jobs {
    Box::into_raw(Box::default())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_architecture_jobs_free(jobs: *mut Jobs) {
    if !jobs.is_null() {
        // SAFETY: The server returns its unique jobs handle after the final call.
        drop(unsafe { Box::from_raw(jobs) });
    }
}

fn response(json: String) -> *mut c_char {
    // SAFETY: Return a terminated copy in the allocator expected by the callers.
    unsafe {
        let ptr = cbm_alloc(OTHER, json.len() + 1).cast::<c_char>();
        if !ptr.is_null() {
            ptr::copy_nonoverlapping(json.as_ptr().cast(), ptr, json.len());
            *ptr.add(json.len()) = 0;
            written(ptr, json.len() + 1);
        }
        ptr
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_architecture_jobs_request(
    jobs: *mut Jobs,
    store: Store,
    project: Text,
    entry: i64,
) -> *mut c_char {
    // SAFETY: This is the entry-only form of the same request.
    unsafe {
        cbm_architecture_jobs_request_query(
            jobs,
            store,
            project,
            entry,
            0,
            ptr::null(),
            false,
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_architecture_jobs_request_query(
    jobs: *mut Jobs,
    store: Store,
    project: Text,
    entry: i64,
    target: i64,
    expected: Text,
    evidence: bool,
) -> *mut c_char {
    let failed = |message| response(envelope("", Some(Err(message))));
    if jobs.is_null()
        || store.is_null()
        || project.is_null()
        || entry < 0
        || target < 0
        || target != 0 && entry == 0
    {
        return failed("Invalid architecture request.");
    }
    // SAFETY: Callers lend live handles and terminated strings. Only owned data crosses threads.
    unsafe {
        let Some(path) = crate::request::optional(cbm_store_db_path(store))
        else {
            return failed("Architecture analysis needs a persisted index.");
        };
        let Some(stamp) = stamp(path) else {
            return failed("Architecture analysis needs a persisted index.");
        };
        let Some(indexed_at) = indexed(store, project) else {
            return failed("Project not found in this index.");
        };
        let db = cbm_store_get_db(store);
        let version = rusqlite::Connection::from_handle(db)
            .and_then(|conn| {
                conn.query_row("PRAGMA data_version", [], |row| {
                    row.get::<_, i64>(0)
                })
            })
            .unwrap_or(-1);
        let Some(db_generation) = generation(store).filter(|_| version >= 0)
        else {
            return failed("Could not identify the index generation.");
        };
        let generation = format!(
            "{}:{stamp}:{version}:{}",
            db_generation.to_string_lossy(),
            ffi::sqlite3_total_changes(db)
        );
        if crate::request::optional(expected)
            .is_some_and(|s| s.to_bytes() != generation.as_bytes())
        {
            return response(envelope(
                &generation,
                Some(Err(
                    "The selected graph generation changed. Reload the overview.",
                )),
            ));
        }
        let key = Key {
            path: path.to_owned(),
            project: CStr::from_ptr(project).to_owned(),
            generation,
            entry,
            target,
            evidence,
        };
        let jobs = &*jobs;
        let mut state = jobs.state.lock().unwrap_or_else(|e| e.into_inner());
        response(state.request(
            Snapshot {
                key,
                indexed_at,
                db_generation,
                stamp,
            },
            &jobs.cancelled,
        ))
    }
}
