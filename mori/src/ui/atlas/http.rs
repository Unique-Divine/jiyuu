//! The graph query routes: open `?project=`, read the parameters the way
//! the C handlers did, call the producer, and reply with its JSON.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::panic;
use std::path::Path;

use rusqlite::params;

use super::api::{blast, bridges, clip, scent, symbol, tree};
use super::flows::{flow, flows, impact, trace};
use super::json::{J, Obj};
use super::repository::repository;
use super::{OTHER, Store, c_str, c_string, cbm_free, each_row, into_c, text};
use crate::ui_handler::{HttpError, QueryStore, Responder, cache_path};
use crate::ui_http_transport::Reply;

unsafe extern "C" {
    fn cbm_atlas_callsite_guards_json(
        store: *mut c_void,
        project: *const c_char,
        file_path: *const c_char,
        line: c_int,
    ) -> *mut c_char;
    fn cbm_store_observed_lookup(
        store: *mut c_void,
        project: *const c_char,
        caller_qn: *const c_char,
        callee_qn: *const c_char,
        count_out: *mut libc::c_longlong,
        label_buf: *mut c_char,
        label_cap: usize,
        last_seen_buf: *mut c_char,
        last_seen_cap: usize,
    ) -> c_int;
}

/// What `cbm_ui_http_query_param` left in a fresh zeroed buffer of `cap`
/// bytes, and whether it succeeded. Several handlers read the buffer even
/// when it failed: `path=src%zz` leaves `src`.
fn param(query: &[u8], key: &[u8], cap: usize) -> (bool, Vec<u8>) {
    for pair in query.split(|&byte| byte == b'&') {
        let (name, value) = match pair.iter().position(|&byte| byte == b'=') {
            Some(eq) => (&pair[..eq], Some(&pair[eq + 1..])),
            None => (pair, None),
        };
        if name != key {
            continue;
        }
        let Some(mut value) = value else {
            return (false, Vec::new());
        };
        let mut out = Vec::new();
        while let [byte, rest @ ..] = value {
            let (decoded, tail) = match (byte, rest) {
                (b'+', _) => (b' ', rest),
                (b'%', [high, low, tail @ ..]) => {
                    match (
                        (*high as char).to_digit(16),
                        (*low as char).to_digit(16),
                    ) {
                        (Some(high), Some(low)) if high * 16 + low != 0 => {
                            ((high * 16 + low) as u8, tail)
                        }
                        _ => return (false, out),
                    }
                }
                (b'%', _) => return (false, out),
                _ => (*byte, rest),
            };
            if out.len() >= cap - 1 {
                return (false, Vec::new());
            }
            out.push(decoded);
            value = tail;
        }
        return (!out.is_empty(), out);
    }
    (false, Vec::new())
}

fn strtoll(digits: &[u8]) -> i64 {
    let digits = c_string(digits).unwrap_or_default();
    // SAFETY: the string is NUL terminated and strtoll keeps no pointer.
    unsafe { libc::strtoll(digits.as_ptr(), std::ptr::null_mut(), 10) }
}

fn atoi(digits: &[u8]) -> i32 {
    let digits = c_string(digits).unwrap_or_default();
    // SAFETY: the string is NUL terminated.
    unsafe { libc::atoi(digits.as_ptr()) }
}

/// `#123` names a node id; anything else is a qualified name.
fn endpoint(value: &[u8]) -> (i64, Option<&[u8]>) {
    match value.strip_prefix(b"#") {
        Some(id) => match strtoll(id) {
            id if id >= 0 => (id, None),
            id => (id, Some(value)),
        },
        None => (-1, Some(value)),
    }
}

// ── Guards and runtime observation attached to trace and flow hops ──

/// The call-site line of the CALLS edge `from → to`, or 0.
fn call_line(store: &Store<'_>, from: i64, to: i64) -> i32 {
    let mut line = 0;
    if let Ok(mut statement) = store.db.prepare(
        "SELECT properties FROM edges WHERE project=?1 AND \
         source_id=?2 AND target_id=?3 AND type='CALLS' LIMIT 1",
    ) {
        each_row(&mut statement, params![store.project(), from, to], |row| {
            if let Some(properties) =
                text(row, 0).and_then(|text| J::parse(&text))
            {
                line = J::int(properties.get("line")) as i32;
            }
            false
        });
    }
    line
}

fn callsite_guards(store: &Store<'_>, file: &[u8], line: i32) -> Option<J> {
    let file = c_string(file)?;
    // SAFETY: the store and strings are live; the result is an OTHER string
    // this block frees.
    let guards = unsafe {
        let json = cbm_atlas_callsite_guards_json(
            store.raw,
            store.project.as_ptr(),
            file.as_ptr(),
            line,
        );
        let copy = c_str(json).map(|json| json.to_bytes().to_vec());
        cbm_free(OTHER, json.cast());
        copy
    }?;
    J::parse(&guards)?.obj()?.get("guards").cloned()
}

/// Attach each hop's guard chain, found at the call site in the caller's
/// file. A trace hop calls from the previous path entry; a flow step from
/// `steps[step.parent]`, and only a non-empty chain is attached. Hops
/// without a resolvable site get nothing.
fn attach_guards(store: &Store<'_>, json: Vec<u8>, is_flow: bool) -> Vec<u8> {
    let key = if is_flow { "steps" } else { "path" };
    let Some(mut doc) = J::parse(&json) else {
        return json;
    };
    let count = doc.get(key).map_or(0, J::len);
    if count < 2 {
        return json;
    }
    let Some(J::Arr(hops)) = doc.obj_mut().and_then(|root| root.get_mut(key))
    else {
        return json;
    };
    for to in 1..count {
        let from = if is_flow {
            match usize::try_from(J::int(hops[to].get("parent"))) {
                Ok(parent) if parent < count => parent,
                _ => continue,
            }
        } else {
            to - 1
        };
        let (from_id, to_id) =
            (J::int(hops[from].get("id")), J::int(hops[to].get("id")));
        let Some(file) = J::str(hops[from].get("file_path")).map(<[u8]>::to_vec)
        else {
            continue;
        };
        let line = call_line(store, from_id, to_id);
        if line <= 0 {
            continue;
        }
        let Some(guards) = callsite_guards(store, &file, line) else {
            continue;
        };
        if is_flow && guards.len() == 0 {
            continue;
        }
        if let Some(hop) = hops[to].obj_mut() {
            hop.put("guards", guards);
        }
    }
    doc.write().unwrap_or(json)
}

/// Ids resolved to qualified names per request: flows revisit parents.
const OBSERVED_MEMO: usize = 64;

/// A hop seen at runtime gains `observed: {count, label, last_seen}`;
/// observation is keyed by qualified name, so ids resolve first. An
/// unobserved hop stays merely possible. `None` keeps the JSON as it was.
fn observe(store: Option<&Store<'_>>, json: &[u8]) -> Option<Vec<u8>> {
    let mut doc = J::parse(json)?;
    let key = match (doc.get("path"), doc.get("steps")) {
        (Some(_), _) => "path",
        (None, Some(_)) => "steps",
        (None, None) => return None,
    };
    let is_trace = key == "path";
    let count = doc.get(key).map_or(0, J::len);
    let lookup = store.filter(|_| count >= 2).and_then(|store| {
        let statement = store
            .db
            .prepare("SELECT qualified_name FROM nodes WHERE id=?1 LIMIT 1")
            .ok()?;
        Some((store, statement))
    });
    if let Some((store, mut statement)) = lookup
        && let Some(J::Arr(hops)) =
            doc.obj_mut().and_then(|root| root.get_mut(key))
    {
        let mut memo: Vec<(i64, Vec<u8>)> = Vec::new();
        for at in usize::from(is_trace)..count {
            let parent = if is_trace {
                at - 1
            } else {
                match usize::try_from(J::int(hops[at].get("parent"))) {
                    Ok(parent) if parent < count => parent,
                    _ => continue,
                }
            };
            let mut names: [Option<Vec<u8>>; 2] = [None, None];
            for (name, id) in names.iter_mut().zip([
                J::int(hops[parent].get("id")),
                J::int(hops[at].get("id")),
            ]) {
                if let Some((_, qn)) = memo.iter().find(|(have, _)| *have == id)
                {
                    *name = Some(qn.clone());
                    continue;
                }
                each_row(&mut statement, [id], |row| {
                    if memo.len() < OBSERVED_MEMO
                        && let Some(qn) = text(row, 0)
                    {
                        let qn = clip(qn, 512);
                        memo.push((id, qn.clone()));
                        *name = Some(qn);
                    }
                    false
                });
            }
            let [Some(caller), Some(callee)] = names else {
                continue;
            };
            let (Some(caller), Some(callee)) =
                (c_string(&caller), c_string(&callee))
            else {
                continue;
            };
            let mut observed: libc::c_longlong = 0;
            let mut label = [0 as c_char; 256];
            let mut last_seen = [0 as c_char; 64];
            // SAFETY: the store and strings are live and the buffers have
            // the stated sizes; the store writes C strings into them.
            let status = unsafe {
                cbm_store_observed_lookup(
                    store.raw,
                    store.project.as_ptr(),
                    caller.as_ptr(),
                    callee.as_ptr(),
                    &mut observed,
                    label.as_mut_ptr(),
                    label.len(),
                    last_seen.as_mut_ptr(),
                    last_seen.len(),
                )
            };
            if status != 0 || observed <= 0 {
                continue;
            }
            // SAFETY: the buffers started zeroed and hold C strings.
            let (label, last_seen) = unsafe {
                (
                    CStr::from_ptr(label.as_ptr()),
                    CStr::from_ptr(last_seen.as_ptr()),
                )
            };
            let mut obs = Obj::new();
            obs.put("count", observed)
                .put("label", J::Str(label.to_bytes().to_vec()))
                .put("last_seen", J::Str(last_seen.to_bytes().to_vec()));
            if let Some(hop) = hops[at].obj_mut() {
                hop.put("observed", obs);
            }
        }
    }
    doc.write()
}

/// Takes ownership of `json`, an OTHER string, and returns it or its
/// replacement.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_attach_observed(
    store: *mut c_void,
    project: *const c_char,
    json: *mut c_char,
) -> *mut c_char {
    // SAFETY: C passes a live store or null, and C strings or null.
    let Some(text) = (unsafe { c_str(json) }) else {
        return json;
    };
    let replaced = panic::catch_unwind(|| {
        let project = unsafe { c_str(project) };
        let store =
            project.and_then(|project| unsafe { Store::new(store, project) });
        observe(store.as_ref(), text.to_bytes())
    });
    let Some(out) = replaced
        .ok()
        .flatten()
        .map(|out| into_c(Some(out)))
        .filter(|out| !out.is_null())
    else {
        return json;
    };
    // SAFETY: the caller handed over this OTHER string.
    unsafe { cbm_free(OTHER, json.cast()) };
    out
}

// ── Routes ───────────────────────────────────────────────────────

const MISSING_PROJECT: HttpError = HttpError(400, "missing project parameter");
/// Bodies past 1 MiB get five seconds: a full repository map can exceed
/// 10 MiB and a busy browser needs longer than the usual one second.
const LARGE_BODY: usize = 1024 * 1024;
const LARGE_BODY_DEADLINE_MS: c_int = 5000;

/// The route's reply when its producer returns nothing or panics.
fn failure(route: &[u8]) -> Option<HttpError> {
    Some(match route {
        b"tree" => HttpError(500, "tree computation failed"),
        b"symbol" => HttpError(404, "symbol not found"),
        b"repository-map" => HttpError(500, "repository map unavailable"),
        b"trace" => HttpError(500, "trace failed"),
        b"impact" => HttpError(500, "impact failed"),
        b"blast" => HttpError(500, "blast failed"),
        b"bridges" => HttpError(500, "bridges failed"),
        b"scent" => HttpError(500, "scent failed"),
        b"flows" => HttpError(500, "flow computation failed"),
        b"flow" => HttpError(404, "unknown flow"),
        _ => return None,
    })
}

fn route_reply(
    route: &[u8],
    cache: &Path,
    query: &[u8],
    failed: HttpError,
) -> Result<Vec<u8>, HttpError> {
    let (ok, project) = param(query, b"project", 256);
    if !ok || project.is_empty() {
        return Err(MISSING_PROJECT);
    }
    let project = CString::new(project).map_err(|_| MISSING_PROJECT)?;
    let opened = QueryStore::open_project(cache, &project)?;
    // SAFETY: the query store stays open until this function returns.
    let store =
        unsafe { Store::new(opened.as_ptr(), &project) }.ok_or(failed)?;
    let value = |key: &[u8], cap| param(query, key, cap).1;
    let json = match route {
        b"tree" => tree(&store, &value(b"path", 512)),
        b"symbol" => {
            let (ok, id) = param(query, b"id", 32);
            let id = if ok && !id.is_empty() {
                strtoll(&id)
            } else {
                -1
            };
            let qn = value(b"qn", 1024);
            let number = |key: &[u8]| match param(query, key, 16) {
                (true, digits) => atoi(&digits),
                _ => 0,
            };
            let (limit, offset) = (number(b"limit"), number(b"offset"));
            if id < 0 && qn.is_empty() {
                return Err(HttpError(400, "missing id or qn parameter"));
            }
            symbol(
                &store,
                id,
                (!qn.is_empty()).then_some(&qn[..]),
                limit,
                offset,
            )
        }
        b"repository-map" => repository(&store),
        b"trace" => {
            let (from, to) = (value(b"from", 1024), value(b"to", 1024));
            let mode = value(b"mode", 16);
            if from.is_empty() || to.is_empty() {
                return Err(HttpError(400, "missing from/to parameter"));
            }
            let mode = if mode.is_empty() {
                &b"calls"[..]
            } else {
                &mode
            };
            trace(&store, endpoint(&from), endpoint(&to), Some(mode))
                .map(|json| match value(b"guards", 8).first() {
                    Some(b'1') => attach_guards(&store, json, false),
                    _ => json,
                })
                .map(|json| observe(Some(&store), &json).unwrap_or(json))
        }
        b"impact" => {
            let node = value(b"node", 1024);
            if node.is_empty() {
                return Err(HttpError(400, "missing node parameter"));
            }
            let (id, qn) = endpoint(&node);
            impact(&store, id, qn)
        }
        b"blast" => {
            let files = value(b"files", 8192);
            if files.is_empty() {
                return Err(HttpError(400, "missing files parameter"));
            }
            blast(&store, &files)
        }
        b"bridges" => bridges(&store),
        b"scent" => {
            let q = value(b"q", 256);
            if q.len() < 2 {
                return Err(HttpError(400, "q must be at least 2 characters"));
            }
            scent(&store, &q)
        }
        b"flows" => flows(&store),
        b"flow" => {
            let id = match param(query, b"id", 16) {
                (true, digits) => atoi(&digits),
                _ => -1,
            };
            flow(&store, id)
                .map(|json| match value(b"guards", 8).first() {
                    Some(b'1') => attach_guards(&store, json, true),
                    _ => json,
                })
                .map(|json| observe(Some(&store), &json).unwrap_or(json))
        }
        _ => None,
    };
    json.ok_or(failed)
}

/// Serve one graph query route, named as the dispatcher names it.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_ui_atlas_reply(
    route: *const c_char,
    cache: *const c_char,
    query: *const c_char,
    reply: Reply,
    context: *mut c_void,
    headers: *const c_char,
    deadline_ms: c_int,
) {
    // SAFETY: the dispatcher passes live NUL-terminated strings for the
    // duration of this call.
    let (route, cache, query) =
        unsafe { (CStr::from_ptr(route), CStr::from_ptr(cache), c_str(query)) };
    let failed =
        failure(route.to_bytes()).unwrap_or(HttpError(404, "not found"));
    let result = panic::catch_unwind(|| {
        let cache = cache_path(cache).ok_or(failed)?;
        route_reply(
            route.to_bytes(),
            cache,
            query.map_or(&[][..], CStr::to_bytes),
            failed,
        )
    })
    .unwrap_or(Err(failed));
    let deadline_ms = match &result {
        Ok(body)
            if route.to_bytes() == b"repository-map"
                && body.len() > LARGE_BODY =>
        {
            LARGE_BODY_DEADLINE_MS
        }
        _ => deadline_ms,
    };
    // SAFETY: the dispatcher owns the reply context and headers until this
    // returns.
    let responder =
        unsafe { Responder::new(reply, context, headers, deadline_ms) };
    responder.run(failed, || result);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn param_leaves_what_the_c_reader_left() {
        for (query, ok, value) in [
            ("path=a%2Fb", true, "a/b"),
            ("path=src%zz", false, "src"),
            ("path=a+b%2", false, "a b"),
            ("path=ab%00c", false, "ab"),
            ("path", false, ""),
            ("path=", false, ""),
            ("paths=x&path=y", true, "y"),
            ("path=&path=y", false, ""),
            ("path=1234", false, ""),
            ("path=123", true, "123"),
        ] {
            assert_eq!(
                param(query.as_bytes(), b"path", 4),
                (ok, value.as_bytes().to_vec()),
                "{query}"
            );
        }
    }

    #[test]
    fn endpoints_read_ids_after_a_hash() {
        assert_eq!(endpoint(b"#12"), (12, None));
        assert_eq!(endpoint(b"#x"), (0, None));
        assert_eq!(endpoint(b"#-3"), (-3, Some(&b"#-3"[..])));
        assert_eq!(endpoint(b"pkg.f"), (-1, Some(&b"pkg.f"[..])));
    }
}
