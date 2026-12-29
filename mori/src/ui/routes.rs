//! Which handler serves a method and path.

use std::ffi::CStr;

use crate::ui_source_routes::Route as Source;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Route {
    Preflight,
    Home,
    Asset,
    NotFound,
    RuntimeConfig,
    Readiness,
    Rpc,
    Layout,
    XrepoSummary,
    XrepoLinks,
    /// A graph query, named as `mori_ui_atlas_reply` expects.
    Atlas(&'static CStr),
    Source(Source),
    RepoInfo,
    Index,
    IndexStatus,
    UiConfig,
    DeleteProject,
    Browse,
    AdrGet,
    AdrSave,
    ProjectHealth,
    Processes,
    AgentEvents,
    Logs,
    UiLog,
}

/// Where a path has to match exactly, and where the start is enough. The
/// daemon keeps its old aliases, such as `/api/tree/legacy`.
#[derive(Clone, Copy, PartialEq)]
enum Match {
    Exact,
    Prefix,
}

use Match::{Exact, Prefix};

/// The standalone server has only the rows marked `true`, and matches all of
/// them exactly. The first match wins, so a longer path comes before its
/// prefix.
const ROUTES: &[(&str, &str, Route, bool, Match)] = &[
    ("GET", "/api/config", Route::RuntimeConfig, false, Exact),
    ("POST", "/api/config", Route::RuntimeConfig, false, Exact),
    ("GET", "/__cbm/ui-readiness", Route::Readiness, false, Exact),
    ("POST", "/rpc", Route::Rpc, true, Exact),
    ("GET", "/api/layout", Route::Layout, true, Prefix),
    (
        "GET",
        "/api/xrepo/summary",
        Route::XrepoSummary,
        true,
        Exact,
    ),
    ("GET", "/api/xrepo/links", Route::XrepoLinks, true, Exact),
    ("GET", "/api/tree", Route::Atlas(c"tree"), true, Prefix),
    (
        "GET",
        "/api/symbol-history",
        Route::Source(Source::SymbolHistory),
        false,
        Prefix,
    ),
    ("GET", "/api/who", Route::Source(Source::Who), false, Prefix),
    ("GET", "/api/symbol", Route::Atlas(c"symbol"), false, Prefix),
    (
        "GET",
        "/api/metrics",
        Route::Source(Source::Metrics),
        false,
        Prefix,
    ),
    ("GET", "/api/why", Route::Source(Source::Why), false, Prefix),
    (
        "GET",
        "/api/handout",
        Route::Source(Source::Handout),
        false,
        Prefix,
    ),
    ("GET", "/api/blast", Route::Atlas(c"blast"), false, Prefix),
    (
        "GET",
        "/api/bridges",
        Route::Atlas(c"bridges"),
        false,
        Prefix,
    ),
    ("GET", "/api/scent", Route::Atlas(c"scent"), false, Prefix),
    ("GET", "/api/trace", Route::Atlas(c"trace"), true, Prefix),
    (
        "GET",
        "/api/repository-map",
        Route::Atlas(c"repository-map"),
        true,
        Exact,
    ),
    (
        "GET",
        "/api/impact-analysis",
        Route::Source(Source::ImpactAnalysis),
        true,
        Exact,
    ),
    ("GET", "/api/impact", Route::Atlas(c"impact"), false, Prefix),
    ("GET", "/api/flows", Route::Atlas(c"flows"), true, Prefix),
    ("GET", "/api/flow", Route::Atlas(c"flow"), true, Exact),
    ("GET", "/api/repo-info", Route::RepoInfo, true, Prefix),
    ("POST", "/api/index", Route::Index, false, Exact),
    ("GET", "/api/index-status", Route::IndexStatus, true, Exact),
    ("GET", "/api/ui-config", Route::UiConfig, false, Exact),
    (
        "DELETE",
        "/api/project",
        Route::DeleteProject,
        false,
        Prefix,
    ),
    ("GET", "/api/browse", Route::Browse, false, Prefix),
    ("GET", "/api/adr", Route::AdrGet, true, Prefix),
    ("POST", "/api/adr", Route::AdrSave, false, Exact),
    (
        "GET",
        "/api/project-health",
        Route::ProjectHealth,
        true,
        Prefix,
    ),
    ("GET", "/api/processes", Route::Processes, false, Exact),
    ("GET", "/api/agent-events", Route::AgentEvents, false, Exact),
    (
        "POST",
        "/api/agent-events",
        Route::AgentEvents,
        false,
        Exact,
    ),
    ("GET", "/api/logs", Route::Logs, false, Prefix),
    ("POST", "/api/ui-log", Route::UiLog, false, Exact),
    ("GET", "/api/ui-log", Route::UiLog, false, Prefix),
];

pub(super) fn select(method: &[u8], path: &[u8], read_only: bool) -> Route {
    if method == b"OPTIONS" {
        return Route::Preflight;
    }
    let found = ROUTES.iter().find(|(verb, pattern, _, standalone, how)| {
        let pattern = pattern.as_bytes();
        verb.as_bytes() == method
            && if read_only {
                *standalone && path == pattern
            } else {
                path == pattern || *how == Prefix && path.starts_with(pattern)
            }
    });
    match found {
        Some(&(_, _, route, _, _)) => route,
        None if read_only && method != b"GET" => Route::NotFound,
        None if path == b"/" => Route::Home,
        None => Route::Asset,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn daemon(method: &str, path: &str) -> Route {
        select(method.as_bytes(), path.as_bytes(), false)
    }

    fn standalone(method: &str, path: &str) -> Route {
        select(method.as_bytes(), path.as_bytes(), true)
    }

    #[test]
    fn every_row_is_reachable() {
        for &(method, path, route, served, how) in ROUTES {
            assert_eq!(daemon(method, path), route, "{method} {path}");
            let alias = daemon(method, &format!("{path}/legacy"));
            assert_eq!(alias == route, how == Prefix, "{method} {path}");
            let expected = match method {
                _ if served => route,
                "GET" => Route::Asset,
                _ => Route::NotFound,
            };
            assert_eq!(standalone(method, path), expected, "{method} {path}");
            assert_ne!(standalone(method, &format!("{path}/legacy")), route);
        }
    }

    #[test]
    fn a_longer_path_wins_over_its_prefix() {
        let atlas = Route::Atlas;
        for (path, route) in [
            (
                "/api/symbol-history/x",
                Route::Source(Source::SymbolHistory),
            ),
            ("/api/symbols", atlas(c"symbol")),
            (
                "/api/impact-analysis",
                Route::Source(Source::ImpactAnalysis),
            ),
            ("/api/impact-analysis/", atlas(c"impact")),
            ("/api/flows", atlas(c"flows")),
            ("/api/flow/", Route::Asset),
            ("/api/index-status/", Route::Asset),
        ] {
            assert_eq!(daemon("GET", path), route, "{path}");
        }
    }

    #[test]
    fn unmatched_requests_fall_back_to_the_frontend() {
        assert_eq!(daemon("GET", "/"), Route::Home);
        assert_eq!(daemon("PUT", "/"), Route::Home);
        assert_eq!(standalone("GET", "/"), Route::Home);
        assert_eq!(standalone("PUT", "/"), Route::NotFound);
        assert_eq!(daemon("GET", "/assets/x.js"), Route::Asset);
        for path in ["/", "/rpc", "/nope"] {
            assert_eq!(daemon("OPTIONS", path), Route::Preflight);
            assert_eq!(standalone("OPTIONS", path), Route::Preflight);
        }
    }
}
