//! Tool ingest_traces: store observed runtime calls beside the graph.
//!
//! The rows are keyed by qualified name, so they survive a reindex. Only a
//! trace whose every name is an indexed symbol is stored. The reply names a
//! sample of the others, so that the producer can fix its naming.

use std::ffi::{CStr, CString, c_char, c_int, c_longlong, c_void};
use std::ptr;

use rusqlite::Connection;
use serde::Serialize;
use serde_json::value::RawValue;

use crate::ffi_output::c_str;
use crate::project_response::text;
use crate::request::{
    Arguments, Reply, Request, Store, integer, native, serve, string, to_json,
};

const MAX_TRACES: usize = 10_000;
const MIN_HOPS: usize = 2;
const MAX_HOPS: usize = 256;
/// Observed pairs that one project keeps.
const MAX_PAIRS: c_longlong = 200_000;
const MAX_EVICTIONS: usize = 32;
const UNMATCHED_SAMPLE: usize = 10;
const OK: c_int = 0;

struct Trace {
    hops: Vec<CString>,
    count: c_longlong,
    /// The `path` member to store, as JSON.
    path: Option<CString>,
}

impl Trace {
    /// `None` for an entry that names no complete path.
    fn decode(entry: &RawValue) -> Option<Self> {
        let entry: Arguments<'_> = serde_json::from_str(entry.get()).ok()?;
        let path = entry.get("path");
        let (names, path) = match path {
            Some(path) if path.get().starts_with('[') => {
                let names: Vec<&RawValue> =
                    serde_json::from_str(path.get()).ok()?;
                if !(MIN_HOPS..=MAX_HOPS).contains(&names.len()) {
                    return None;
                }
                let names: Vec<_> =
                    names.into_iter().map(string).collect::<Option<_>>()?;
                let path = to_json(&names)?;
                (names, Some(path))
            }
            _ => {
                let name = |key| entry.get(key).and_then(string);
                let names = vec![name("caller")?, name("callee")?];
                (names, path.and_then(to_json_raw))
            }
        };
        let hops: Vec<_> = names.iter().map(|name| native(name)).collect();
        if hops.iter().any(|name| name.is_empty()) {
            return None;
        }
        // yyjson_get_int keeps the low 32 bits.
        let count = entry.get("count").and_then(integer).unwrap_or(0) as i32;
        Some(Self {
            hops,
            count: count.max(1).into(),
            path,
        })
    }
}

fn to_json_raw(value: &RawValue) -> Option<CString> {
    CString::new(value.get()).ok()
}

#[derive(Default, Serialize)]
struct Body {
    status: &'static str,
    label: String,
    pairs_stored: usize,
    paths_stored: usize,
    pairs_unmatched: usize,
    unmatched_sample: Vec<String>,
    #[serde(skip_serializing_if = "is_zero")]
    malformed: usize,
    pair_total: c_longlong,
    #[serde(skip_serializing_if = "is_zero")]
    evicted_runs: usize,
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

/// Evict whole runs, oldest first: part of a run would look like a complete
/// recording. Returns the pairs left.
fn evict(
    store: &Store<'_>,
    project: &CStr,
    label: &CStr,
    evicted: &mut usize,
) -> c_longlong {
    // SAFETY: The store and the name are live for each call.
    let count = || unsafe {
        cbm_store_observed_pair_total(store.as_ptr(), c_str(project))
    };
    let mut total = count();
    for _ in 0..MAX_EVICTIONS {
        if total <= MAX_PAIRS {
            break;
        }
        let mut oldest = ptr::null_mut();
        // SAFETY: C writes an owned label, released here with free.
        let this_run = unsafe {
            if cbm_store_observed_evict_oldest_label(
                store.as_ptr(),
                c_str(project),
                &mut oldest,
            ) != OK
            {
                break;
            }
            let this_run = !oldest.is_null() && CStr::from_ptr(oldest) == label;
            libc::free(oldest.cast());
            this_run
        };
        *evicted += 1;
        total = count();
        // This run alone is over the limit.
        if this_run {
            break;
        }
    }
    total
}

fn ingest(request: &Request<'_>) -> Result<CString, Reply> {
    let project = &*request.required_project()?;
    // Held until the writer is closed, through every write and eviction. The
    // cached store is resolved under it, so it is the current generation.
    let _lease = request.active_lease(project)?;
    let reader = request.unverified_store(project)?;

    let arguments = Arguments::parse(request.arguments).unwrap_or_default();
    let traces: Vec<&RawValue> = arguments
        .get("traces")
        .and_then(|traces| serde_json::from_str(traces.get()).ok())
        .unwrap_or_default();
    if traces.is_empty() || traces.len() > MAX_TRACES {
        return Err(Reply::error(
            c"traces is required: a non-empty array (max 10000) of {path: [qualified_name, ...]} or {caller, callee} entries",
        ));
    }
    let label = arguments
        .string("label")
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| c"unlabeled".to_owned());

    // The open also creates the observation tables that an old database lacks.
    let store = request.writer(reader).ok_or_else(|| {
        Reply::error(c"could not open the project store for writing")
    })?;
    let unreadable = || Reply::error(c"store is not queryable");
    // SAFETY: The store outlives the connection, which does not close it.
    let db = unsafe {
        Connection::from_handle(cbm_store_get_db(store.as_ptr()).cast())
    }
    .map_err(|_| unreadable())?;
    let mut exists = db
        .prepare(
            "SELECT 1 FROM nodes WHERE project=?1 AND qualified_name=?2 \
             LIMIT 1",
        )
        .map_err(|_| unreadable())?;
    let name = project.to_string_lossy();

    let mut body = Body {
        status: "stored",
        label: text(&label),
        ..Body::default()
    };
    let mut unmatched: Vec<CString> = Vec::new();
    // Without a transaction each write below commits on its own.
    let _ = db.execute_batch("BEGIN IMMEDIATE");
    for trace in traces {
        let Some(trace) = Trace::decode(trace) else {
            body.malformed += 1;
            continue;
        };
        // Look every name up first: part of a path is not a real journey.
        let mut resolved = true;
        for hop in trace.hops.iter() {
            if exists
                .exists((&*name, hop.to_string_lossy()))
                .unwrap_or(false)
            {
                continue;
            }
            resolved = false;
            if unmatched.len() < UNMATCHED_SAMPLE && !unmatched.contains(hop) {
                unmatched.push(hop.clone());
            }
        }
        if !resolved {
            body.pairs_unmatched += trace.hops.len() - 1;
            continue;
        }
        for pair in trace.hops.windows(2) {
            // SAFETY: The store is live and C reads the terminated strings.
            let status = unsafe {
                cbm_store_observed_upsert_pair(
                    store.as_ptr(),
                    c_str(project),
                    c_str(&pair[0]),
                    c_str(&pair[1]),
                    c_str(&label),
                    trace.count,
                )
            };
            body.pairs_stored += usize::from(status == OK);
        }
        if let Some(path) = &trace.path {
            // SAFETY: As above.
            let status = unsafe {
                cbm_store_observed_upsert_path(
                    store.as_ptr(),
                    c_str(project),
                    c_str(path),
                    c_str(&label),
                    trace.count,
                )
            };
            body.paths_stored += usize::from(status == OK);
        }
    }
    drop(exists);
    let _ = db.execute_batch("COMMIT");

    body.unmatched_sample = unmatched.iter().map(|name| text(name)).collect();
    body.pair_total = evict(&store, project, &label, &mut body.evicted_runs);
    Ok(to_json(&body).expect("the reply has only strings and numbers"))
}

/// # Safety
/// The dispatcher passes its live server and a terminated argument string.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_mcp_ingest_traces(
    server: *mut c_void,
    arguments: *const c_char,
) -> *mut c_char {
    // SAFETY: The dispatcher keeps both alive for this call.
    unsafe {
        serve(
            server,
            arguments,
            c"ingest_traces failed",
            |request| match ingest(request) {
                Ok(body) => Reply::text(&body),
                Err(reply) => reply,
            },
        )
    }
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_get_db(store: *mut c_void) -> *mut c_void;
    fn cbm_store_observed_upsert_pair(
        store: *mut c_void,
        project: *const c_char,
        caller: *const c_char,
        callee: *const c_char,
        label: *const c_char,
        count: c_longlong,
    ) -> c_int;
    fn cbm_store_observed_upsert_path(
        store: *mut c_void,
        project: *const c_char,
        path: *const c_char,
        label: *const c_char,
        count: c_longlong,
    ) -> c_int;
    fn cbm_store_observed_pair_total(
        store: *mut c_void,
        project: *const c_char,
    ) -> c_longlong;
    fn cbm_store_observed_evict_oldest_label(
        store: *mut c_void,
        project: *const c_char,
        label: *mut *mut c_char,
    ) -> c_int;
}
