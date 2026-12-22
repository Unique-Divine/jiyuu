//! The routes that read git or source files as well as the graph: metrics,
//! who, symbol-history, impact-analysis, why and handout.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::panic;
use std::path::Path;

use crate::ui_atlas::Store;
use crate::ui_atlas_handout::handout_html;
use crate::ui_atlas_impact::request_json;
use crate::ui_atlas_metrics::{metrics_json, symbol_history_json, who_json};
use crate::ui_atlas_why::{Selector, why_json};
use crate::ui_handler::{
    HttpError, MAX_PROJECT_NAME, Query, QueryStore, Responder, cache_path,
};
use crate::ui_http_transport::Reply;

const MISSING_PROJECT: HttpError = HttpError(400, "missing project parameter");
const MAX_FILE: usize = 1023;
const MAX_NUMBER: usize = 31;
/// Impact paths and names have larger buffers.
const MAX_SELECTION: usize = 2047;

/// The routes, numbered as `mori_ui_source_route_t` in
/// `http_server_internal.h`.
#[derive(Clone, Copy)]
enum Route {
    Metrics,
    Who,
    SymbolHistory,
    ImpactAnalysis,
    Why,
    Handout,
}

impl Route {
    fn from_c(route: c_int) -> Option<Self> {
        Some(match route {
            0 => Self::Metrics,
            1 => Self::Who,
            2 => Self::SymbolHistory,
            3 => Self::ImpactAnalysis,
            4 => Self::Why,
            5 => Self::Handout,
            _ => return None,
        })
    }

    /// The reply when the producer has none.
    fn failure(self) -> HttpError {
        match self {
            Self::Metrics => HttpError(500, "metrics computation failed"),
            Self::Who => HttpError(500, "who failed"),
            Self::SymbolHistory => HttpError(500, "symbol history failed"),
            Self::ImpactAnalysis => {
                HttpError(500, "impact analysis unavailable")
            }
            Self::Why => HttpError(404, "symbol not found"),
            Self::Handout => HttpError(500, "handout generation failed"),
        }
    }

    fn reply(
        self,
        cache: &Path,
        query: Query<'_>,
    ) -> Result<Vec<u8>, HttpError> {
        let project = query
            .text(b"project", MAX_PROJECT_NAME)
            .ok_or(MISSING_PROJECT)?;
        let store = QueryStore::open_project(cache, &project)?;
        // SAFETY: the guard keeps the store open through this function.
        let source =
            unsafe { Store::borrow(store.as_ptr()) }.ok_or(self.failure())?;
        let name = project.to_bytes();
        let text = |key, max| query.lossy_text(key, max);
        let number = |text: &CStr| {
            // SAFETY: strtoll reads a NUL-terminated string.
            unsafe { libc::strtoll(text.as_ptr(), std::ptr::null_mut(), 10) }
        };
        match self {
            Self::Metrics => metrics_json(source, name),
            Self::Handout => handout_html(source, &project),
            Self::Who => {
                let file = text(b"file", MAX_FILE);
                if file.is_empty() {
                    return Err(HttpError(400, "missing file parameter"));
                }
                who_json(source, name, file.to_bytes())
            }
            Self::SymbolHistory => {
                let file = text(b"file", MAX_FILE);
                let start = number(&text(b"start", MAX_NUMBER));
                let end = number(&text(b"end", MAX_NUMBER));
                if file.is_empty() || start < 1 || end < start {
                    return Err(HttpError(
                        400,
                        "missing or invalid file/start/end",
                    ));
                }
                symbol_history_json(source, name, file.to_bytes(), start, end)
            }
            Self::ImpactAnalysis => {
                let file = text(b"file", MAX_SELECTION);
                let node = text(b"node", MAX_SELECTION);
                let (id, qualified_name) =
                    match node.to_bytes().strip_prefix(b"#") {
                        Some(id) => {
                            let id = CString::new(id).unwrap_or_default();
                            (number(&id), &b""[..])
                        }
                        None => (-1, node.to_bytes()),
                    };
                let refresh = text(b"refresh", 7).as_c_str() == c"1";
                request_json(
                    source,
                    name,
                    file.to_bytes(),
                    id,
                    qualified_name,
                    refresh,
                )
            }
            Self::Why => {
                let id = text(b"id", MAX_NUMBER);
                let qualified_name = text(b"qn", 1023);
                if id.is_empty() && qualified_name.is_empty() {
                    return Err(HttpError(400, "missing id or qn parameter"));
                }
                let id = if id.is_empty() { -1 } else { number(&id) };
                let selector = if id >= 0 {
                    Selector::Id(id)
                } else {
                    Selector::QualifiedName(
                        Some(qualified_name.to_bytes())
                            .filter(|name| !name.is_empty()),
                    )
                };
                let upward = text(b"dir", 7).as_c_str() != c"down";
                why_json(source, name, &selector, upward)
            }
        }
        .ok_or(self.failure())
    }
}

/// Serve one of the routes above.
///
/// The dispatcher passes live NUL-terminated strings, and the reply context
/// of the request, through this call.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_ui_source_reply(
    route: c_int,
    cache: *const c_char,
    query: *const c_char,
    reply: Reply,
    context: *mut c_void,
    json_headers: *const c_char,
    html_headers: *const c_char,
    deadline_ms: c_int,
) {
    let Some(route) = Route::from_c(route) else {
        return;
    };
    // SAFETY: both strings are live through this call.
    let (cache, query) =
        unsafe { (CStr::from_ptr(cache), CStr::from_ptr(query)) };
    let result = panic::catch_unwind(|| {
        let cache = cache_path(cache).ok_or(route.failure())?;
        route.reply(cache, Query(query.to_bytes()))
    })
    .unwrap_or(Err(route.failure()));
    // Only the page itself is HTML. Its errors are JSON.
    let headers = match (route, &result) {
        (Route::Handout, Ok(_)) => html_headers,
        _ => json_headers,
    };
    // SAFETY: the context and headers are live through this call.
    unsafe { Responder::new(reply, context, headers, deadline_ms) }
        .run(route.failure(), || result);
}
