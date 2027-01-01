//! The C entry point of [`crate::delta_proxy`].

use crate::delta_proxy::{self as proxy, Failure, Proxy};
use crate::delta_rows_ffi::{Store, bytes, connection};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::null;

unsafe extern "C" {
    fn cbm_gbuf_set_next_id(graph: *mut c_void, id: i64);
    fn cbm_gbuf_upsert_node(
        graph: *mut c_void,
        label: *const c_char,
        name: *const c_char,
        qualified_name: *const c_char,
        file_path: *const c_char,
        start_line: c_int,
        end_line: c_int,
        properties: *const c_char,
    ) -> i64;
    fn cbm_log(level: c_int, message: *const c_char, ...);
}

/// `value` up to its first zero byte, where C ends a string.
pub(crate) fn text(value: &[u8]) -> CString {
    let end = value.iter().position(|&b| b == 0).unwrap_or(value.len());
    CString::new(&value[..end]).unwrap_or_default()
}

pub(crate) const INFO: c_int = 1;
pub(crate) const ERROR: c_int = 3;

/// Write a log line with up to three fields.
pub(crate) fn log(level: c_int, message: &CStr, fields: &[(&CStr, &CStr)]) {
    debug_assert!(fields.len() <= 3);
    let field = |i: usize| {
        fields
            .get(i)
            .map_or((null(), null()), |(k, v)| (k.as_ptr(), v.as_ptr()))
    };
    let [a, b, c] = [field(0), field(1), field(2)];
    // SAFETY: every string is terminated and lives through the call. The first
    // null key ends the list.
    unsafe {
        cbm_log(
            level,
            message.as_ptr(),
            a.0,
            a.1,
            b.0,
            b.1,
            c.0,
            c.1,
            null::<c_char>(),
        );
    }
}

/// Add `node` under its own id, and return the id that it got.
///
/// # Safety
/// `graph` is a live graph buffer.
pub(crate) unsafe fn put(graph: *mut c_void, node: &Proxy<'_>) -> i64 {
    // SAFETY: the caller upholds it, and the buffer copies the strings.
    unsafe {
        cbm_gbuf_set_next_id(graph, node.id);
        cbm_gbuf_upsert_node(
            graph,
            text(node.label).as_ptr(),
            text(node.name).as_ptr(),
            text(node.qualified_name).as_ptr(),
            text(node.file).as_ptr(),
            node.lines.0,
            node.lines.1,
            text(&node.properties).as_ptr(),
        )
    }
}

/// Load the proxies into `graph`, and return the highest id in the database.
/// New nodes get the ids after it. Returns -1 on failure.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_preseed(
    store: Store,
    project: *const c_char,
    graph: *mut c_void,
) -> i64 {
    // SAFETY: C lends the store, the project and the graph for this call.
    unsafe {
        let Some(db) = connection(store) else {
            return -1;
        };
        let Ok(max_id) = proxy::max_id(&db) else {
            return -1;
        };
        let count =
            match proxy::preseed(&db, bytes(project), |node| put(graph, node)) {
                Ok(count) => count,
                Err(Failure::Id(name)) => {
                    log(
                        ERROR,
                        c"delta.preseed_id_mismatch",
                        &[(c"qn", &text(&name))],
                    );
                    return -1;
                }
                Err(Failure::Sql(_)) => return -1,
            };
        cbm_gbuf_set_next_id(graph, max_id + 1);
        let count = text(count.to_string().as_bytes());
        log(INFO, c"delta.preseed", &[(c"proxies", &count)]);
        max_id
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_shared_definitions(
    store: Store,
    project: *const c_char,
    visit: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char),
    data: *mut c_void,
) -> bool {
    // SAFETY: C lends the store and the project for this call, and `visit`
    // keeps neither string.
    unsafe {
        connection(store).is_some_and(|db| {
            proxy::shared_definitions(&db, bytes(project), |name, file| {
                visit(data, text(name).as_ptr(), text(file).as_ptr());
            })
            .is_ok()
        })
    }
}
