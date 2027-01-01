//! The MCP tool trace_path, and its older name trace_call_path.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;

use serde_json::value::RawValue;

use crate::ffi_output::c_str;
use crate::request::{
    Arguments, Reply, Request, elements, native, serve, string, to_json,
};
use crate::snippet_window::response::native::{Node, suggestions};
use crate::trace_page::{Pagination, Params, Watermark};
use crate::trace_predecessor;
use graph::{EdgeInfo, Graph, OwnedNode, Rows, Visited, Walk};
use render::Trace;

mod edge_text;
pub(crate) mod graph;
mod possibles;
mod render;
pub(crate) mod resolve;
mod unresolved;

/// The most nodes, and the most edges, that one trace visits.
const MAX_ROWS: c_int = 5_000;
const MAX_KINDS: usize = 16;
const BYTES_PER_TOKEN: usize = 4;
const LOG_DEBUG: c_int = 0;
const LOG_WARN: c_int = 2;

/// `cbm_mcp_get_int_arg`: the default stands in for anything but an `int`.
pub(crate) fn int(arguments: &Arguments, key: &str, default: c_int) -> c_int {
    arguments
        .get(key)
        .and_then(|value| value.get().parse().ok())
        .unwrap_or(default)
}

/// `cbm_mcp_get_bool_arg`: only the JSON value `true` counts.
pub(crate) fn flag(arguments: &Arguments, key: &str) -> bool {
    arguments
        .get(key)
        .is_some_and(|value| value.get() == "true")
}

pub(crate) fn wants_json(arguments: &Arguments) -> bool {
    arguments.string("format").as_deref() == Some(c"json")
}

/// Log one or two pairs of a key and a value.
pub(crate) fn log_debug(
    message: &CStr,
    first: [&CStr; 2],
    second: Option<[&CStr; 2]>,
) {
    let [key, value] = first.map(c_str);
    let [next, last] = second.map_or([ptr::null(); 2], |pair| pair.map(c_str));
    // SAFETY: C reads the terminated pairs up to the first NULL.
    unsafe {
        cbm_log(
            LOG_DEBUG,
            c_str(message),
            key,
            value,
            next,
            last,
            ptr::null::<c_char>(),
        );
    }
}

/// Limit a client's traversal depth to the ceiling, with a warning.
fn clamp_depth(depth: c_int, tool: &CStr) -> c_int {
    // SAFETY: C reads its configuration.
    let cap = unsafe { cbm_mcp_max_depth() };
    if depth <= cap {
        return depth;
    }
    let [requested, limit] =
        [depth, cap].map(|value| native(&value.to_string()));
    // SAFETY: C reads the terminated pairs up to the NULL.
    unsafe {
        cbm_log(
            LOG_WARN,
            c_str(c"mcp.depth_capped"),
            c_str(c"tool"),
            c_str(tool),
            c_str(c"requested"),
            c_str(&requested),
            c_str(c"cap"),
            c_str(&limit),
            ptr::null::<c_char>(),
        );
    }
    cap
}

/// # Safety
/// `tool` must be a live terminated string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_clamp_depth(
    depth: c_int,
    tool: *const c_char,
) -> c_int {
    // SAFETY: The caller lends the tool name for this call.
    clamp_depth(depth, unsafe { CStr::from_ptr(tool) })
}

/// # Safety
/// A non-null `strategy` must be a live terminated string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_edge_strategy_class(
    strategy: *const c_char,
) -> *const c_char {
    // SAFETY: The caller lends the string for this call.
    unsafe { crate::request::optional(strategy) }
        .and_then(|strategy| edge_text::strategy_class(strategy.to_bytes()))
        .map_or(ptr::null(), c_str)
}

/// The edge types of a mode that has its own.
fn mode_kinds(mode: Option<&CStr>) -> &'static [&'static CStr] {
    match mode.unwrap_or_default().to_bytes() {
        b"data_flow" => &[c"CALLS", c"DATA_FLOWS"],
        b"cross_service" => &[
            c"HTTP_CALLS",
            c"ASYNC_CALLS",
            c"DATA_FLOWS",
            c"CALLS",
            c"CROSS_HTTP_CALLS",
            c"CROSS_ASYNC_CALLS",
            c"CROSS_CHANNEL",
            c"CROSS_GRPC_CALLS",
            c"CROSS_GRAPHQL_CALLS",
            c"CROSS_TRPC_CALLS",
        ],
        // Traffic, object references, ordering, controllers, what an object
        // declares and deploys, and the services its environment addresses.
        b"topology" => &[
            c"INFRA_MAPS",
            c"USAGE",
            c"DEPENDS_ON",
            c"HANDLES",
            c"DEFINES",
            c"DEPLOYS",
            c"CONNECTS_TO",
        ],
        // What a CI job or script puts on a cluster, starts and calls.
        b"deploy" => &[c"DEPLOYS", c"SPAWNS", c"CALLS"],
        // What a workload runs: its image, Dockerfile, program and
        // environment.
        b"run" => &[
            c"INFRA_MAPS",
            c"USAGE",
            c"DEPENDS_ON",
            c"SPAWNS",
            c"CONFIGURES",
        ],
        _ => &[c"CALLS"],
    }
}

/// The nodes that carry the requested name.
enum Matches {
    One(OwnedNode),
    Many(Rows<Node>),
}

impl Matches {
    /// Try the bare name, then the qualified name, then a qualified name
    /// without its signature.
    fn find(graph: Graph<'_>, name: &CStr) -> Self {
        let named = graph.nodes_by_name(name);
        if !named.is_empty() {
            return Self::Many(named);
        }
        graph.node_by_qn(name).map_or_else(
            || Self::Many(graph.nodes_by_qn_base(name, false)),
            Self::One,
        )
    }

    fn nodes(&self) -> &[Node] {
        match self {
            Self::One(node) => std::slice::from_ref(node),
            Self::Many(nodes) => nodes,
        }
    }
}

struct Row<'a> {
    node: &'a Node,
    hop: c_int,
}

/// The rows of one direction in (hop, node ID) order.
#[derive(Default)]
struct Leg<'a> {
    rows: Vec<Row<'a>>,
    edges: Vec<&'a EdgeInfo>,
    truncated: bool,
    edges_truncated: bool,
    /// The edge that precedes each row, once a page needs it.
    previous: Vec<Option<usize>>,
}

impl<'a> Leg<'a> {
    /// Merge the walks from every node of one symbol, such as a function and
    /// its declaration stub. A row keeps its shortest distance.
    fn merge(walks: &'a [Visited], include_tests: bool) -> Self {
        const MAX: usize = MAX_ROWS as usize;
        let mut leg = Self::default();
        let mut rows = HashMap::new();
        let mut edges = HashSet::new();
        for walk in walks {
            leg.truncated |= walk.truncated();
            leg.edges_truncated |= walk.edges_truncated();
            for visited in walk.nodes() {
                if let Some(&index) = rows.get(&visited.node.id) {
                    let row: &mut Row = &mut leg.rows[index];
                    row.hop = row.hop.min(visited.hop);
                } else if leg.rows.len() >= MAX {
                    leg.truncated = true;
                } else {
                    rows.insert(visited.node.id, leg.rows.len());
                    leg.rows.push(Row {
                        node: &visited.node,
                        hop: visited.hop,
                    });
                }
            }
            for edge in walk.edges() {
                let key = (edge.source_id, edge.target_id, edge.kind());
                if edges.contains(&key) {
                    continue;
                }
                if leg.edges.len() >= MAX {
                    leg.edges_truncated = true;
                } else {
                    edges.insert(key);
                    leg.edges.push(edge);
                }
            }
        }
        // Hidden rows must not use up a page or become a cursor.
        leg.rows.retain(|row| {
            include_tests || !edge_text::is_test_file(row.node.path())
        });
        leg.rows.sort_unstable_by_key(|row| (row.hop, row.node.id));
        leg
    }

    fn watermarks(&self) -> Vec<Watermark> {
        self.rows
            .iter()
            .map(|row| Watermark {
                hop: row.hop,
                node_id: row.node.id,
            })
            .collect()
    }

    fn find_previous(&mut self, inbound: bool, roots: &[Node]) {
        if self.rows.is_empty() || self.edges.is_empty() {
            return;
        }
        let roots: Vec<_> = roots.iter().map(|root| root.id).collect();
        let hops: Vec<_> =
            self.rows.iter().map(|row| (row.node.id, row.hop)).collect();
        let edges: Vec<_> = self
            .edges
            .iter()
            .map(|edge| trace_predecessor::Edge {
                source_id: edge.source_id,
                target_id: edge.target_id,
                kind: edge.kind().to_bytes(),
            })
            .collect();
        self.previous =
            trace_predecessor::project(inbound, &roots, &hops, &edges);
        let direction = if inbound { c"inbound" } else { c"outbound" };
        log_debug(
            c"trace_path.predecessor",
            [c"backend", c"rust"],
            Some([c"direction", direction]),
        );
    }
}

/// The two recursion flags that analysis stored on the traced nodes: true if
/// any node records true, and unknown unless every node records a value.
fn recursion(nodes: &[Node]) -> [Option<bool>; 2] {
    let mut flags = [Some(false); 2];
    for node in nodes {
        let properties = Arguments::parse(node.properties()).unwrap_or_default();
        for (flag, key) in flags.iter_mut().zip(["self_recursive", "recursive"])
        {
            match properties.get(key).map(RawValue::get) {
                Some("true") => *flag = Some(true),
                Some("false") => {}
                _ if *flag != Some(true) => *flag = None,
                _ => {}
            }
        }
    }
    flags
}

fn not_found(name: &CStr) -> Reply {
    #[derive(serde::Serialize)]
    struct NotFound<'a> {
        error: &'a str,
        function_name: &'a str,
        hint: &'a str,
    }
    let reply = crate::project_response::encode_text(name).and_then(|name| {
        to_json(&NotFound {
            error: "function not found",
            function_name: &name,
            hint: "Use search_graph(name_pattern=...) to find the exact \
                   qualified name, then pass it to trace_path.",
        })
    });
    Reply::error(reply.as_deref().unwrap_or(c"function not found"))
}

fn invalid_direction(direction: &CStr) -> Reply {
    let mut message = [
        b"invalid direction \"",
        direction.to_bytes(),
        "\" — use \"inbound\" (callers), \"outbound\" (callees), or \"both\""
            .as_bytes(),
    ]
    .concat();
    message.truncate(255);
    Reply::error(&CString::new(message).expect("no NUL in the message"))
}

fn respond(request: &Request<'_>) -> Result<Reply, Reply> {
    let arguments = Arguments::parse(request.arguments).unwrap_or_default();
    let name = arguments
        .string("function_name")
        .ok_or_else(|| Reply::error(c"function_name is required"))?;
    let project = request.project();
    let store = request.read_store(project.as_deref())?;
    let project = project.unwrap_or_default();
    // SAFETY: The server keeps the store open for the request.
    let graph = unsafe { Graph::new(store.as_ptr(), &project) };

    let mode = arguments.string("mode");
    let given_direction = arguments.string("direction");
    let direction = given_direction.as_deref().unwrap_or(c"both");
    let depth = clamp_depth(int(&arguments, "depth", 3), c"trace_call_path");
    let limit = int(&arguments, "limit", 100).clamp(1, MAX_ROWS);
    let tokens = int(&arguments, "max_output_tokens", 3_200);
    let risk = flag(&arguments, "risk_labels");
    let tests = flag(&arguments, "include_tests");
    let evidence = flag(&arguments, "include_evidence");
    let overrides = flag(&arguments, "include_overrides");
    let listed: Vec<Option<CString>> = arguments
        .get("edge_types")
        .and_then(elements)
        .unwrap_or_default()
        .into_iter()
        .map(|kind| string(kind).map(|kind| native(&kind)))
        .collect();

    let generation = graph.generation();
    let pagination = Pagination::decode(
        &Params {
            project: &project,
            function_name: &name,
            direction,
            mode: mode.as_deref(),
            parameter_name: arguments.string("parameter_name").as_deref(),
            depth,
            limit,
            include_tests: tests,
            risk_labels: risk,
            include_evidence: evidence,
            include_overrides: overrides,
        },
        listed
            .iter()
            .map(|kind| kind.as_deref().unwrap_or(c"<non-string>")),
        &generation,
        arguments.string("cursor").as_deref(),
    )
    .map_err(Reply::error)?;
    let (outbound, inbound) = match direction.to_bytes() {
        b"both" => (true, true),
        b"outbound" => (true, false),
        b"inbound" => (false, true),
        _ => return Err(invalid_direction(direction)),
    };
    if !pagination.fits(outbound, inbound) {
        return Err(Reply::error(
            c"invalid_cursor: cursor leg is incompatible with the requested \
              direction — re-run the original query without 'cursor'",
        ));
    }

    let matches = Matches::find(graph, &name);
    let nodes = matches.nodes();
    if nodes.is_empty() {
        return Err(not_found(&name));
    }
    if resolve::pick(nodes).is_none() {
        return Ok(suggestions(&name, nodes));
    }

    let mut kinds: Vec<&CStr> = listed
        .iter()
        .flatten()
        .take(MAX_KINDS)
        .map(|k| &**k)
        .collect();
    if kinds.is_empty() {
        kinds = mode_kinds(mode.as_deref()).to_vec();
    }
    let data_flow = mode.as_deref() == Some(c"data_flow");
    let reads_edges = data_flow || evidence;
    let walk = |wanted: bool, direction: &CStr| {
        let walk = Walk {
            direction,
            kinds: &kinds,
            depth,
            edge_limit: if reads_edges { MAX_ROWS } else { 0 },
        };
        let roots = if wanted { nodes } else { &[] };
        roots
            .iter()
            .map(|root| graph.walk(root.id, &walk))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| {
                Reply::error(
                    c"trace traversal failed; inspect index_status and retry",
                )
            })
    };
    // The store finds every reachable node whatever the page size is, so one
    // walk gives the exact totals and the rows of each later page.
    let walks = [walk(outbound, c"outbound")?, walk(inbound, c"inbound")?];
    let mut callees = Leg::merge(&walks[0], tests);
    let mut callers = Leg::merge(&walks[1], tests);

    let marks = [callees.watermarks(), callers.watermarks()];
    let start = pagination
        .start(&marks[0], &marks[1])
        .map_err(Reply::error)?;
    let page =
        |rows| pagination.page(&generation, &marks[0], &marks[1], start, rows);
    let first = page(limit as usize);
    if reads_edges && first.outbound > 0 {
        callees.find_previous(false, nodes);
    }
    if reads_edges && first.inbound > 0 {
        callers.find_previous(true, nodes);
    }

    let calls = kinds.contains(&c"CALLS");
    let possibles = (overrides && outbound && calls).then(|| {
        possibles::find(
            graph,
            nodes,
            &callees.rows,
            start.outbound..start.outbound + first.outbound,
            tests,
        )
    });
    // The first page also has the callers of the traced nodes themselves.
    let is_first = start.outbound + start.inbound == 0;
    let possible_callers = (inbound && calls).then(|| {
        let page = start.inbound..start.inbound + first.inbound;
        let roots = if is_first { nodes } else { &[] };
        let rows = callers.rows[page].iter().map(|row| row.node);
        possibles::callers(graph, roots.iter().chain(rows), tests)
    });
    let unresolved = if calls {
        unresolved::find(
            graph,
            nodes,
            outbound.then_some(&callees.rows),
            inbound.then_some(&callers.rows),
        )
    } else {
        (false, false)
    };
    let trace = Trace {
        name: &name,
        direction,
        mode: mode.as_deref(),
        json: wants_json(&arguments),
        recursion: recursion(nodes),
        calls,
        outbound,
        inbound,
        unresolved,
        callees,
        callers,
        possibles,
        possible_callers,
        tests,
        risk,
        data_flow,
        evidence,
        start,
        budget: tokens.clamp(128, 1_000_000) as usize * BYTES_PER_TOKEN,
    };
    let text = trace.fit(first.outbound + first.inbound, page);
    Ok(Reply::text(text.as_deref().unwrap_or_default()))
}

/// # Safety
/// `server` must be the live server, and a non-null `arguments` a terminated
/// string, for the whole call.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_mcp_trace_path(
    server: *mut c_void,
    arguments: *const c_char,
) -> *mut c_char {
    // SAFETY: The dispatcher supplies both for this call.
    unsafe {
        serve(server, arguments, c"trace_path failed", |request| {
            respond(request).unwrap_or_else(|reply| reply)
        })
    }
}

unsafe extern "C" {
    fn cbm_log(level: c_int, message: *const c_char, ...);
    fn cbm_mcp_max_depth() -> c_int;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_values_do_not_overflow_a_request_stack() {
        let deep = "[".repeat(100_000) + &"]".repeat(100_000);
        let json = native(&format!(
            r#"{{"edge_types":[{deep},"CALLS"],"depth":{deep},"mode":{deep},
                "risk_labels":{deep},"callee":"x"}}"#
        ));
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                let arguments = Arguments::parse(&json).unwrap_or_default();
                let kinds =
                    arguments.get("edge_types").and_then(elements).unwrap();
                assert_eq!(string(kinds[0]), None);
                assert_eq!(string(kinds[1]).as_deref(), Some("CALLS"));
                assert_eq!(int(&arguments, "depth", 3), 3);
                assert_eq!(arguments.string("mode"), None);
                assert!(!flag(&arguments, "risk_labels"));
                assert!(unresolved::sites(&json).is_none());
                let detail = native(&format!("[{deep}]"));
                assert_eq!(unresolved::sites(&detail).unwrap().len(), 1);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn integers_outside_int_use_the_default() {
        for (value, expected) in [
            ("7", 7),
            ("-7", -7),
            ("3000000000", 3),
            ("18446744073709551615", 3),
            ("2.0", 3),
            ("\"2\"", 3),
            ("null", 3),
        ] {
            let json = native(&format!(r#"{{"n":{value}}}"#));
            let arguments = Arguments::parse(&json).unwrap_or_default();
            assert_eq!(int(&arguments, "n", 3), expected, "{value}");
        }
    }
}
