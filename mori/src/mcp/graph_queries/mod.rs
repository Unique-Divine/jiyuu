//! Tools get_graph_schema, search_graph and query_graph.

use std::ffi::{CStr, CString, c_char, c_int, c_void};

mod bm25;
mod cursor;
mod native;
mod output;
mod query;
mod schema;
mod search;
#[cfg(test)]
pub(crate) use search::semantic_paging_for_test;

pub(crate) use output::lines;

use crate::request::{Arguments, Reply, serve};

const DEFAULT_OUTPUT_TOKENS: c_int = 3200;
const BYTES_PER_TOKEN: usize = 4;

/// The last row that search_graph and query_graph can show.
const MAX_VISIBLE_ROWS: c_int = 99_998;

/// The output budget in bytes. Tokenizers differ, bytes do not.
fn output_budget(arguments: &Arguments<'_>) -> usize {
    let tokens = arguments
        .int("max_output_tokens", DEFAULT_OUTPUT_TOKENS)
        .clamp(128, 1_000_000);
    tokens as usize * BYTES_PER_TOKEN
}

fn is_json(arguments: &Arguments<'_>) -> bool {
    arguments.string("format").as_deref() == Some(c"json")
}

fn reply(payload: Option<CString>) -> Reply {
    payload.map_or_else(
        || Reply::error(c"out of memory"),
        |payload| Reply::text(&payload),
    )
}

fn fits(payload: &Option<CString>, budget: usize) -> bool {
    payload
        .as_ref()
        .is_some_and(|payload| payload.count_bytes() <= budget)
}

fn relation(exact: bool) -> &'static CStr {
    if exact { c"eq" } else { c"gte" }
}

/// # Safety
/// The dispatcher lends the live server and the terminated arguments.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_mcp_get_graph_schema(
    server: *mut c_void,
    arguments: *const c_char,
) -> *mut c_char {
    // SAFETY: The dispatcher upholds this contract.
    unsafe {
        serve(
            server,
            arguments,
            c"get_graph_schema failed",
            schema::handle,
        )
    }
}

/// # Safety
/// The dispatcher lends the live server and the terminated arguments.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_mcp_search_graph(
    server: *mut c_void,
    arguments: *const c_char,
) -> *mut c_char {
    // SAFETY: The dispatcher upholds this contract.
    unsafe { serve(server, arguments, c"search_graph failed", search::handle) }
}

/// # Safety
/// The dispatcher lends the live server and the terminated arguments.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_mcp_query_graph(
    server: *mut c_void,
    arguments: *const c_char,
) -> *mut c_char {
    // SAFETY: The dispatcher upholds this contract.
    unsafe { serve(server, arguments, c"query_graph failed", query::handle) }
}
