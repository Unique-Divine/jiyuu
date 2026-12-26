//! The MCP tool get_code_snippet: find the symbol, then read its source.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::{ptr, slice};

use super::response::native::{Input, Node, respond, suggestions};
use super::{Window, WindowRequest, plan, source};
use crate::ffi_output::{self, c_str};
use crate::file_outline::request::TreeBuffer;
use crate::request::{Arguments, Owned, Reply, Request, optional, serve};
use crate::trace_tools::graph::{Graph, Rows};
use crate::trace_tools::{flag, int, log_debug, resolve, wants_json};

const MAX_NEIGHBORS: c_int = 10;
const MACRO_SUFFIX: &[u8] = b"#macro";
/// The longest qualified name of a macro that the lookup tries.
const MAX_MACRO_NAME: usize = 511;

/// A PDF is indexed as text, and its page sections keep that text as their
/// docstring. Its bytes are not source.
fn is_pdf(path: &CStr) -> bool {
    path.to_bytes()
        .last_chunk::<4>()
        .is_some_and(|end| end.eq_ignore_ascii_case(b".pdf"))
}

fn pdf_text(node: &Node) -> Option<Vec<u8>> {
    let text = Arguments::parse(node.properties())
        .ok()?
        .string("docstring")?;
    (!text.is_empty()).then(|| source::text(text.to_bytes()))
}

/// The state of a file on disk against the bytes that were indexed.
struct Capture {
    freshness: Option<&'static CStr>,
    verified: bool,
    drift: bool,
    /// The file, when it was read to check its hash. The snippet comes from
    /// these bytes, so a concurrent write cannot change it.
    file: Option<TreeBuffer>,
}

impl Capture {
    fn none() -> Self {
        Self {
            freshness: None,
            verified: false,
            drift: false,
            file: None,
        }
    }

    fn read(
        request: &Request<'_>,
        graph: Graph<'_>,
        root: &CStr,
        path: &CStr,
    ) -> Self {
        let mut file = TreeBuffer::default();
        let (mut outside, mut verified, mut read) = (false, false, false);
        // SAFETY: C reads the terminated strings, fills the live outputs and
        // returns a static string.
        let freshness = unsafe {
            optional(cbm_mcp_coverage_path_freshness_capture(
                graph.as_ptr(),
                c_str(graph.project),
                c_str(root),
                c_str(path),
                &mut outside,
                &mut verified,
                &mut file,
                &mut read,
            ))
        };
        #[cfg(feature = "native-engine-test-seams")]
        // SAFETY: The server is live, and the hook borrows the path.
        unsafe {
            cbm_mcp_run_snippet_capture_test_hook(request.server(), c_str(path));
        }
        #[cfg(not(feature = "native-engine-test-seams"))]
        let _ = request;
        let current = matches!(freshness, Some(f) if f == c"metadata_match" || f == c"content_match");
        Self {
            freshness,
            verified,
            drift: verified && !current,
            file: read.then_some(file),
        }
    }

    /// The lines of the window. A path outside the project is never read.
    fn source(
        &self,
        root: &CStr,
        path: &CStr,
        window: &Window,
    ) -> Option<Vec<u8>> {
        // SAFETY: C reads the terminated paths.
        if !unsafe { cbm_path_within_root(c_str(root), c_str(path)) } {
            return None;
        }
        if let Some(file) = &self.file {
            return source::captured(window, file.bytes());
        }
        // SAFETY: C reads the terminated path and returns an owned string.
        let lines = Owned(unsafe {
            cbm_mcp_read_file_lines(c_str(path), window.start, window.end)
        });
        lines.text().map(|text| source::text(text.to_bytes()))
    }
}

/// The names of the callers or callees that C allocated.
struct Names {
    data: *mut *mut c_char,
    count: c_int,
}

impl Names {
    const NONE: Self = Self {
        data: ptr::null_mut(),
        count: 0,
    };

    fn get(&self) -> Vec<&[u8]> {
        if self.count <= 0 || self.data.is_null() {
            return Vec::new();
        }
        // SAFETY: C allocated this many names, each terminated or NULL.
        unsafe { slice::from_raw_parts(self.data, self.count as usize) }
            .iter()
            .filter_map(|&name| unsafe { optional(name) })
            .map(CStr::to_bytes)
            .collect()
    }
}

impl Drop for Names {
    fn drop(&mut self) {
        for index in 0..usize::try_from(self.count).unwrap_or_default() {
            // SAFETY: This guard owns the array and its strings.
            drop(Owned(unsafe { *self.data.add(index) }));
        }
        drop(Owned(self.data.cast()));
    }
}

fn snippet(
    request: &Request<'_>,
    arguments: &Arguments<'_>,
    node: &Node,
    match_method: Option<&'static CStr>,
) -> Reply {
    // This can reopen the server's store, so read the handle after it.
    // SAFETY: The server is live, and C returns an owned string.
    let root = Owned(unsafe {
        cbm_mcp_get_project_root(request.server(), c_str(node.project_name()))
    })
    .text();
    // SAFETY: The server keeps this store open for the rest of the request.
    let graph = unsafe {
        Graph::new(cbm_mcp_server_store(request.server()), node.project_name())
    };
    let source_mode = arguments.string("source_mode");
    let full = source_mode.as_deref() == Some(c"full");
    let window = plan(&WindowRequest {
        node_start: node.start_line,
        node_end: node.end_line,
        requested_start: int(arguments, "start_line", 0),
        max_lines: int(arguments, "max_lines", 0),
        max_output_tokens: int(
            arguments,
            "max_output_tokens",
            if full { 0 } else { 2_500 },
        ),
        explicit_full: full,
        explicit_outline: source_mode.as_deref() == Some(c"outline"),
        container: matches!(
            node.label_text().to_bytes(),
            b"File" | b"Module" | b"Class" | b"Interface"
        ),
    });

    let mut capture = Capture::none();
    let mut absolute = None;
    let mut text = None;
    if window.outline {
        // An outline shows no source.
    } else if is_pdf(node.path()) {
        text = pdf_text(node);
    } else if let Some(root) =
        root.as_deref().filter(|_| !node.file_path.is_null())
    {
        capture = Capture::read(request, graph, root, node.path());
        // Other lines can be at the indexed line numbers after a change.
        if !capture.drift {
            let path = [root.to_bytes(), b"/", node.path().to_bytes()].concat();
            let path = CString::new(path).expect("two C strings have no NUL");
            text = capture.source(root, &path, &window);
            absolute = Some(path);
        }
    }

    let generation = graph.generation();
    let members = window.outline.then(|| graph.nodes_by_file(node.path()));
    let coverage = (!node.path().is_empty())
        .then(|| graph.coverage(node.path()))
        .filter(|rows: &Rows<_>| rows.complete);
    let (mut callers, mut callees) = (0, 0);
    let (mut caller_names, mut callee_names) = (Names::NONE, Names::NONE);
    // SAFETY: C writes the live outputs, and the guards own what it allocates.
    unsafe {
        cbm_store_node_degree(
            graph.as_ptr(),
            node.id,
            &mut callers,
            &mut callees,
        );
        ffi_output::written(&callers, 1);
        ffi_output::written(&callees, 1);
        if flag(arguments, "include_neighbors") {
            cbm_store_node_neighbor_names(
                graph.as_ptr(),
                node.id,
                MAX_NEIGHBORS,
                &mut caller_names.data,
                &mut caller_names.count,
                &mut callee_names.data,
                &mut callee_names.count,
            );
        }
    }
    let reply = respond(&Input {
        node,
        window: &window,
        store: graph.as_ptr(),
        display_path: absolute.as_deref().unwrap_or(node.path()).to_bytes(),
        generation: generation.to_bytes(),
        source: text.as_deref(),
        freshness: capture.freshness.unwrap_or_default().to_bytes(),
        match_method: match_method.map(CStr::to_bytes),
        members: members.as_deref().unwrap_or_default(),
        coverage: coverage.as_deref().unwrap_or_default(),
        caller_names: caller_names.get(),
        callee_names: callee_names.get(),
        member_offset: int(arguments, "member_offset", 0),
        member_limit: int(arguments, "member_limit", 50),
        callers,
        callees,
        content_verified: capture.verified,
        source_drift: capture.drift,
        json_format: wants_json(arguments),
    });
    log_debug(c"get_code_snippet.response", [c"backend", c"rust"], None);
    reply
}

fn handle(request: &Request<'_>) -> Result<Reply, Reply> {
    let arguments = Arguments::parse(request.arguments).unwrap_or_default();
    let name = arguments
        .string("qualified_name")
        .ok_or_else(|| Reply::error(c"qualified_name is required"))?;
    let project = request.project();
    let store = request.read_store(project.as_deref())?;
    let project = project.unwrap_or_default();
    // SAFETY: The lookups below end before the store can be reopened.
    let graph = unsafe { Graph::new(store.as_ptr(), &project) };
    if let Some(node) = graph.node_by_qn(&name) {
        return Ok(snippet(request, &arguments, &node, None));
    }

    let macro_name = || {
        let macro_name = [name.to_bytes(), MACRO_SUFFIX].concat();
        (macro_name.len() <= MAX_MACRO_NAME)
            .then(|| CString::new(macro_name).expect("no NUL in the name"))
    };
    // A name without its signature, a partial name, a partial name without
    // its signature, and last a C macro, which loses to a definition.
    type Lookup<'a> = &'a dyn Fn() -> Option<Rows<Node>>;
    let tiers: [(Lookup<'_>, &'static CStr); 4] = [
        (&|| Some(graph.nodes_by_qn_base(&name, false)), c"base"),
        (&|| Some(graph.nodes_by_qn_suffix(&name)), c"suffix"),
        (&|| Some(graph.nodes_by_qn_base(&name, true)), c"suffix"),
        (
            &|| macro_name().map(|name| graph.nodes_by_qn_suffix(&name)),
            c"suffix",
        ),
    ];
    for (lookup, method) in tiers {
        let Some(nodes) = lookup().filter(|nodes| !nodes.is_empty()) else {
            continue;
        };
        return Ok(match resolve::pick(&nodes) {
            Some(node) => snippet(request, &arguments, node, Some(method)),
            None => suggestions(&name, &nodes),
        });
    }
    Err(Reply::error(
        c"symbol not found. Use search_graph(name_pattern=\"...\") first to \
          discover the exact qualified_name, then pass it to get_code_snippet.",
    ))
}

/// # Safety
/// `server` must be the live server, and a non-null `arguments` a terminated
/// string, for the whole call.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_mcp_get_code_snippet(
    server: *mut c_void,
    arguments: *const c_char,
) -> *mut c_char {
    // SAFETY: The dispatcher supplies both for this call.
    unsafe {
        serve(server, arguments, c"get_code_snippet failed", |request| {
            handle(request).unwrap_or_else(|reply| reply)
        })
    }
}

unsafe extern "C" {
    fn cbm_mcp_get_project_root(
        server: *mut c_void,
        project: *const c_char,
    ) -> *mut c_char;
    fn cbm_mcp_server_store(server: *mut c_void) -> *mut c_void;
    fn cbm_mcp_coverage_path_freshness_capture(
        store: *mut c_void,
        project: *const c_char,
        root: *const c_char,
        path: *const c_char,
        outside: *mut bool,
        verified: *mut bool,
        captured: *mut TreeBuffer,
        captured_ok: *mut bool,
    ) -> *const c_char;
    #[cfg(feature = "native-engine-test-seams")]
    fn cbm_mcp_run_snippet_capture_test_hook(
        server: *mut c_void,
        path: *const c_char,
    );
    fn cbm_path_within_root(root: *const c_char, path: *const c_char) -> bool;
    fn cbm_mcp_read_file_lines(
        path: *const c_char,
        start: c_int,
        end: c_int,
    ) -> *mut c_char;
    fn cbm_store_node_degree(
        store: *mut c_void,
        id: i64,
        callers: *mut c_int,
        callees: *mut c_int,
    );
    fn cbm_store_node_neighbor_names(
        store: *mut c_void,
        id: i64,
        limit: c_int,
        callers: *mut *mut *mut c_char,
        caller_count: *mut c_int,
        callees: *mut *mut *mut c_char,
        callee_count: *mut c_int,
    ) -> c_int;
}
