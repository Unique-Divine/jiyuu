//! Tool get_architecture: the request rules and the order of the report.

use std::ffi::{CStr, CString, c_char, c_void};

mod cycles;
pub(crate) mod native;
mod report;

use cycles::Cycles;
use native::{Architecture, Schema};
use report::{Cell, Report};

use crate::request::{
    Arguments, Reply, Request, Store, boolean, integer, native as c_text, serve,
    string,
};

const SYSTEM_STRUCTURE: &CStr = c"system_structure";
const CYCLES: &CStr = c"cycles";

/// The aspects schema enum in the registry lists the same names for clients.
const VALID_ASPECTS: [&CStr; 15] = [
    c"all",
    c"overview",
    c"structure",
    c"dependencies",
    c"routes",
    c"languages",
    c"packages",
    c"entry_points",
    c"hotspots",
    c"boundaries",
    c"layers",
    c"file_tree",
    c"clusters",
    CYCLES,
    SYSTEM_STRUCTURE,
];

/// The default leaves out the file tree, which alone can fill the context of
/// an agent on a mid-size repository.
const DEFAULT_ASPECTS: [&CStr; 3] = [c"languages", c"packages", c"entry_points"];
const DEFAULT_HINT: &CStr = c"Summary view (default). More on request via aspects:[...] — structure, dependencies, routes, hotspots, boundaries, layers, clusters, file_tree — or [\"all\"] for everything.";

/// Names past this count are neither checked nor passed to the store.
const MAX_ASPECTS: usize = 16;
const MAX_MESSAGE: usize = 511;

const CROSS_TYPES: [&CStr; 6] = [
    c"CROSS_HTTP_CALLS",
    c"CROSS_ASYNC_CALLS",
    c"CROSS_CHANNEL",
    c"CROSS_GRPC_CALLS",
    c"CROSS_GRAPHQL_CALLS",
    c"CROSS_TRPC_CALLS",
];

/// The `aspects` argument, or `None` when it is not an array.
struct Aspects(Option<Vec<Option<CString>>>);

impl Aspects {
    fn decode(arguments: &Arguments<'_>) -> Self {
        let items: Option<Vec<&serde_json::value::RawValue>> = arguments
            .get("aspects")
            .and_then(|value| serde_json::from_str(value.get()).ok());
        Self(items.map(|items| {
            items
                .into_iter()
                .map(|item| string(item).map(|name| c_text(&name)))
                .collect()
        }))
    }

    fn names(&self) -> impl Iterator<Item = &CStr> {
        self.0.iter().flatten().flatten().map(CString::as_c_str)
    }

    /// True only for a name in the request. Aspects cycles and
    /// system_structure read the whole call graph, so neither the default nor
    /// "all" selects them.
    fn named(&self, aspect: &CStr) -> bool {
        self.names().any(|name| name == aspect)
    }

    fn wanted(&self, aspect: &CStr) -> bool {
        self.0.is_none()
            || self.names().any(|name| {
                name == c"all" || name == c"overview" || name == aspect
            })
    }
}

fn unknown_aspect(name: &CStr) -> Reply {
    let mut message = b"Unknown aspect '".to_vec();
    message.extend(name.to_bytes());
    message.extend(b"'. Valid: ");
    message.extend(VALID_ASPECTS.map(CStr::to_bytes).join(&b", "[..]));
    message.push(b'.');
    message.truncate(MAX_MESSAGE);
    Reply::error(&CString::new(message).expect("C strings have no NUL"))
}

fn system_structure(
    request: &Request<'_>,
    store: &Store<'_>,
    project: &CStr,
    arguments: &Arguments<'_>,
    aspects: &Aspects,
    path: Option<&CStr>,
    evidence: bool,
) -> Reply {
    // Some(0) is an absent node ID, None an invalid one.
    let node_id = |key| match arguments.get(key) {
        None => Some(0),
        Some(value) => integer(value).filter(|id| *id > 0),
    };
    let generation = match arguments.get("expected_generation") {
        None => Some(None),
        Some(value) => string(value)
            .filter(|token| (1..512).contains(&token.len()))
            .map(Some),
    };
    let alone = aspects.0.as_ref().is_some_and(|items| items.len() == 1)
        && path.is_none_or(CStr::is_empty);
    let (true, Some(entry), Some(target), Some(generation)) = (
        alone,
        node_id("entry_node_id"),
        node_id("target_node_id"),
        generation,
    ) else {
        return invalid_structure_request();
    };
    if target != 0 && entry == 0 {
        return invalid_structure_request();
    }
    native::system_structure(
        request,
        store,
        project,
        entry,
        target,
        generation.map(|token| c_text(&token)).as_deref(),
        evidence,
    )
}

fn invalid_structure_request() -> Reply {
    Reply::error(
        c"Request system_structure alone, without path; entry_node_id must be a positive integer when supplied. target_node_id requires entry_node_id; expected_generation must be a nonempty generation token.",
    )
}

fn architecture(request: &Request<'_>) -> Reply {
    let project = request.project();
    let store = match request.store(project.as_deref()) {
        Ok(store) => store,
        Err(reply) => return reply,
    };
    let project = project.expect("the store of a missing project is an error");
    let arguments = Arguments::parse(request.arguments).unwrap_or_default();
    let path = arguments.string("path");

    let evidence = match arguments.get("include_behavior_evidence") {
        None => false,
        Some(value) => match boolean(value) {
            Some(evidence) => evidence,
            None => {
                return Reply::error(
                    c"include_behavior_evidence must be a boolean.",
                );
            }
        },
    };
    let aspects = Aspects::decode(&arguments);
    if evidence && !aspects.named(SYSTEM_STRUCTURE) {
        return Reply::error(
            c"include_behavior_evidence=true requires aspects:[\"system_structure\"].",
        );
    }
    let mut selected: Vec<&CStr> = aspects.names().take(MAX_ASPECTS).collect();
    if let Some(name) =
        selected.iter().find(|name| !VALID_ASPECTS.contains(name))
    {
        return unknown_aspect(name);
    }
    if aspects.named(SYSTEM_STRUCTURE) {
        return system_structure(
            request,
            &store,
            &project,
            &arguments,
            &aspects,
            path.as_deref(),
            evidence,
        );
    }
    let default = selected.is_empty();
    if default {
        selected.extend(DEFAULT_ASPECTS);
    }

    let schema = Schema::read(&store, &project, path.as_deref());
    let found = Architecture::read(&store, &project, path.as_deref(), &selected);
    let mut report =
        Report::new(arguments.string("format").as_deref() == Some(c"json"));

    report.text(c"project", &project);
    if default {
        report.text(c"aspects_hint", DEFAULT_HINT);
    }
    let [nodes, edges] = native::counts(&store, &project, path.as_deref());
    if let Some(scope) = path.as_deref().and_then(native::normalized) {
        report.text(c"path", &scope);
        let [root_nodes, root_edges] = native::counts(&store, &project, None);
        report.int(c"root_total_nodes", root_nodes);
        report.int(c"root_total_edges", root_edges);
        report.int(c"scoped_total_nodes", nodes);
        report.int(c"scoped_total_edges", edges);
    }
    report.int(c"total_nodes", nodes);
    report.int(c"total_edges", edges);

    // JSON keeps these two tables when they are empty.
    let empty = report.is_json();
    let counted = |row| -> [Cell<'_>; 2] {
        let row: &native::CountRow = row;
        [Cell::Text(row.name()), Cell::Int(row.count)]
    };
    let labels = schema.node_labels();
    if aspects.wanted(c"structure") && (empty || !labels.is_empty()) {
        report.table(c"node_labels", [c"label", c"count"], labels, counted);
    }
    let types = schema.edge_types();
    if aspects.wanted(c"dependencies") && (empty || !types.is_empty()) {
        report.table(c"edge_types", [c"type", c"count"], types, counted);
    }
    if aspects.wanted(c"routes") {
        report.patterns(&schema.patterns());
    }
    found.report(&mut report);

    let cross: Vec<_> = CROSS_TYPES
        .iter()
        .filter_map(|name| {
            types
                .iter()
                .find(|row| row.name() == *name)
                .map(|row| (*name, row.count))
        })
        .collect();
    report.cross_repo_links(&cross);

    if aspects.named(CYCLES)
        && let Some(edges) = native::CallEdges::read(&store, &project)
    {
        let cycles = Cycles::find(edges.sources(), edges.targets());
        report.cycles(&cycles, edges.len(), edges.truncated(), |id| {
            native::qualified_name(&store, id)
        });
    }
    report.finish()
}

/// # Safety
/// The dispatcher passes its live server and a terminated argument string.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_mcp_get_architecture(
    server: *mut c_void,
    arguments: *const c_char,
) -> *mut c_char {
    // SAFETY: The dispatcher keeps both alive for this call.
    unsafe { serve(server, arguments, c"get_architecture failed", architecture) }
}
