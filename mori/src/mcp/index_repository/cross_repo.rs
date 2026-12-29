//! Mode cross-repo-intelligence: link the calls between indexed projects.

use std::ffi::{CStr, CString};

use super::json::{Json, Object};
use super::json_reply;
use super::native::{self, CrossRepo, Host};
use crate::project_response::text;
use crate::request::project::Lease;
use crate::request::{Arguments, Reply, Request, elements, native, string};

const MAX_TARGETS: usize = 4096;
const NAME_CAPACITY: usize = 256;
const EVERY_PROJECT: &CStr = c"*";

const NO_TARGETS: &CStr = c"{\"error\":\"target_projects is required for cross-repo-intelligence mode. Use [\\\"*\\\"] for all projects. Run list_projects to see available.\"}";
const NOTHING_RESOLVED: &CStr = c"cross-repo-intelligence resolved zero target projects: no indexed project other than the source matched target_projects. Index the other service first (run list_projects to see what is indexed); existing cross-repo edges were left unchanged.";

pub(super) fn link(
    request: &Request<'_>,
    host: &Host,
    arguments: &Arguments<'_>,
    root: &CStr,
    name: Option<CString>,
) -> Result<Reply, Reply> {
    let project = match name {
        Some(name) if !native::is_valid_name(&name) => {
            return Err(Reply::error(c"invalid project name"));
        }
        Some(name) => name,
        None => native::name_from_path(root)
            .ok_or_else(|| Reply::error(c"cannot derive project name"))?,
    };
    let targets = targets(arguments).map_err(Reply::error)?;
    let result = {
        let _leases = Leases::take(request, &project, &targets)
            .filter(|_| !request.cancelled())
            .ok_or_else(|| {
                Reply::error(
                    c"cross-repo operation cancelled or blocked by active indexing",
                )
            })?;
        CrossRepo::link(host, &project, &targets)
    };
    if result.no_targets {
        return Err(Reply::error(NOTHING_RESOLVED));
    }
    if result.failed {
        return Err(Reply::error(
            c"cross-repo source or target project is missing, invalid, or not indexed",
        ));
    }
    Ok(json_reply(&body(&project, &result), result.cancelled))
}

/// The target names in order, each once.
fn targets(arguments: &Arguments<'_>) -> Result<Vec<CString>, &'static CStr> {
    let names = arguments
        .get("target_projects")
        .and_then(elements)
        .filter(|names| !names.is_empty())
        .ok_or(NO_TARGETS)?;
    if names.len() > MAX_TARGETS {
        return Err(c"too many cross-repo target projects");
    }
    let mut targets = names
        .into_iter()
        .map(|name| {
            string(name).map(|name| native(&name)).filter(|name| {
                (1..NAME_CAPACITY).contains(&name.count_bytes())
                    && (name.as_c_str() == EVERY_PROJECT
                        || native::is_valid_name(name))
            })
        })
        .collect::<Option<Vec<_>>>()
        .ok_or(c"target_projects must contain valid project names or '*'")?;
    if targets.len() > 1
        && targets.iter().any(|name| name.as_c_str() == EVERY_PROJECT)
    {
        return Err(c"target_projects wildcard '*' must be the only entry");
    }
    targets.sort_unstable();
    targets.dedup();
    Ok(targets)
}

/// The leases of every project that the links change, last taken first freed.
struct Leases<'a>(Vec<Lease<'a>>);

impl<'a> Leases<'a> {
    /// Every request takes its leases in one order, so two requests cannot
    /// wait for each other. As in daemon/project_lock.rs, names that differ
    /// only in the case of ASCII letters share a lease.
    fn take(
        request: &Request<'_>,
        project: &'a CStr,
        targets: &'a [CString],
    ) -> Option<Self> {
        let mut names: Vec<&CStr> =
            targets.iter().map(CString::as_c_str).collect();
        if names != [EVERY_PROJECT] {
            names.push(project);
        }
        let folded = |name: &&CStr| name.to_bytes().to_ascii_lowercase();
        names.sort_unstable_by_key(|name| (folded(name), *name));
        names.dedup_by_key(|name| folded(name));
        let mut held = Self(Vec::new());
        for name in names {
            held.0.push(request.lease(name)?);
        }
        Some(held)
    }
}

impl Drop for Leases<'_> {
    fn drop(&mut self) {
        while self.0.pop().is_some() {}
    }
}

fn body(project: &CStr, result: &CrossRepo) -> Object<'static> {
    let status = if result.cancelled {
        "cancelled"
    } else {
        "success"
    };
    let mut out = Object::default()
        .with("status", status)
        .with("mode", "cross-repo-intelligence")
        .with("project", text(project));
    if result.cancelled {
        out.put("partial_results", result.partial_results);
        out.put(
            "message",
            if result.partial_results {
                "cross-repo operation cancelled with partial results; completed database writes were retained"
            } else {
                "cross-repo operation cancelled before database writes"
            },
        );
    }
    let links = [
        ("cross_http_calls", result.http),
        ("cross_async_calls", result.asynchronous),
        ("cross_channel", result.channel),
        ("cross_grpc_calls", result.grpc),
        ("cross_graphql_calls", result.graphql),
        ("cross_trpc_calls", result.trpc),
    ];
    out.put("projects_scanned", result.projects_scanned);
    for (key, count) in links {
        out.put(key, count);
    }
    let total: i32 = links.iter().map(|(_, count)| count).sum();
    out.put("total_cross_edges", total);
    out.put("elapsed_ms", result.elapsed_ms);
    // "*" leaves out a graph that it cannot link. Name them, so that a partial
    // result does not look complete.
    let skipped: Vec<_> = result
        .skipped()
        .map(|(name, reason)| {
            let hint = if reason == c"root_missing" {
                "its folder is gone; remove the index with delete_project"
            } else {
                "reindex this project"
            };
            Object::default()
                .with("name", text(name))
                .with("reason", text(reason))
                .with("hint", hint)
        })
        .collect();
    if !skipped.is_empty() {
        out.put("skipped_projects", Json::List(skipped));
    }
    out
}
