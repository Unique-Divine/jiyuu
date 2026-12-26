//! Tool compare_graphs: node and edge identities that only one of two
//! indexed projects has.

use std::ffi::{CStr, CString, c_char, c_int, c_void};

use serde::Serialize;

use crate::ffi_output::{self, c_str};
use crate::project_response::encode_text;
use crate::request::{
    Arguments, Malformed, Reply, Request, integer, native, optional, serve,
    string, to_json,
};

const DEFAULT_LIMIT: i32 = 200;
const MAX_LIMIT: i32 = 1_000;
const DEFAULT_SCAN_LIMIT: i32 = 2_000_000;
const MAX_SCAN_LIMIT: i32 = 10_000_000;
/// Encoded bytes of one `items` array.
const SET_BYTE_BUDGET: usize = 512 * 1024;

// Match CBM_STORE_* in store.h.
const OK: c_int = 0;
const NOT_FOUND: c_int = -2;
const CANCELLED: c_int = -3;
const SCAN_LIMIT: c_int = -4;
const CALLBACK_ERR: c_int = -5;

struct Failure {
    code: &'static str,
    message: &'static str,
}

const fn failure(code: &'static str, message: &'static str) -> Failure {
    Failure { code, message }
}

const fn invalid(message: &'static str) -> Failure {
    failure("invalid_arguments", message)
}

const REQUEST_CANCELLED: Failure =
    failure("cancelled", "compare_graphs cancelled for this request");
const ALLOCATION_FAILED: Failure =
    failure("allocation_failed", "could not allocate comparison result");

impl Failure {
    fn reply(&self) -> Reply {
        #[derive(Serialize)]
        struct Body {
            error: &'static str,
            code: &'static str,
        }
        let body = to_json(&Body {
            error: self.message,
            code: self.code,
        });
        Reply::error(
            body.as_deref()
                .unwrap_or(c"compare_graphs failed: out of memory"),
        )
    }
}

struct Options {
    base: CString,
    target: CString,
    limit: usize,
    scan_limit: u64,
}

fn bounded(
    arguments: &Arguments<'_>,
    key: &str,
    default: i32,
    maximum: i32,
    range: &'static str,
) -> Result<i32, Failure> {
    let value = match arguments.get(key) {
        None => default,
        // yyjson_get_int keeps the low 32 bits.
        Some(value) => integer(value)
            .ok_or(invalid("limit values must be integers"))?
            as i32,
    };
    if !(1..=maximum).contains(&value) {
        return Err(invalid(range));
    }
    Ok(value)
}

impl Options {
    fn decode(json: &CStr) -> Result<Self, Failure> {
        let arguments = Arguments::parse(json).map_err(|error| {
            invalid(match error {
                Malformed::Json => "arguments must be valid JSON",
                Malformed::NotAnObject => "arguments must be an object",
            })
        })?;
        if arguments.keys().any(|key| {
            !matches!(
                native(key).to_bytes(),
                b"base_project" | b"target_project" | b"limit" | b"scan_limit"
            )
        }) {
            return Err(invalid("unknown argument"));
        }
        let project = |key| {
            arguments
                .get(key)
                .and_then(string)
                .filter(|name| !name.is_empty())
                .map(|name| native(&name))
        };
        let (Some(base), Some(target)) =
            (project("base_project"), project("target_project"))
        else {
            return Err(invalid(
                "base_project and target_project are required non-empty strings",
            ));
        };
        if base == target {
            return Err(invalid(
                "base_project and target_project must be distinct",
            ));
        }
        let limit = bounded(
            &arguments,
            "limit",
            DEFAULT_LIMIT,
            MAX_LIMIT,
            "limit must be between 1 and 1000",
        )?;
        let scan_limit = bounded(
            &arguments,
            "scan_limit",
            DEFAULT_SCAN_LIMIT,
            MAX_SCAN_LIMIT,
            "scan_limit must be between 1 and 10000000",
        )?;
        Ok(Self {
            base,
            target,
            limit: limit as usize,
            scan_limit: scan_limit as u64,
        })
    }
}

/// Replace every byte outside a valid UTF-8 sequence with U+FFFD.
fn lossy(text: &CStr) -> CString {
    let mut out = String::with_capacity(text.count_bytes());
    for chunk in text.to_bytes().utf8_chunks() {
        out.push_str(chunk.valid());
        out.extend(chunk.invalid().iter().map(|_| '\u{FFFD}'));
    }
    CString::new(out).expect("a C string has no NUL")
}

fn encoded(text: &CStr) -> Option<String> {
    encode_text(text).map(|text| text.into_owned())
}

/// # Safety
/// `text` is NULL or a live terminated string.
unsafe fn identity(text: *const c_char, encodings: usize) -> Option<String> {
    // SAFETY: The caller supplies a live string.
    let mut text = lossy(unsafe { optional(text) }?);
    for _ in 1..encodings {
        text = native(&encoded(&text)?);
    }
    encoded(&text)
}

#[repr(C)]
struct NativeNode {
    qualified_name: *const c_char,
    label: *const c_char,
    file_path: *const c_char,
}

#[repr(C)]
struct NativeEdge {
    source: NativeNode,
    target: NativeNode,
    edge_type: *const c_char,
    local_name_gen: *const c_char,
}

trait Item: Serialize + Sized {
    type Native;

    /// # Safety
    /// The strings of `row` are live.
    unsafe fn read(row: &Self::Native, encodings: usize) -> Option<Self>;
}

#[derive(Serialize)]
struct Node {
    qualified_name: String,
    label: String,
    file_path: String,
}

impl Item for Node {
    type Native = NativeNode;

    unsafe fn read(row: &NativeNode, encodings: usize) -> Option<Self> {
        // SAFETY: The store lends these strings for the callback.
        unsafe {
            Some(Self {
                qualified_name: identity(row.qualified_name, encodings)?,
                label: identity(row.label, encodings)?,
                file_path: identity(row.file_path, encodings)?,
            })
        }
    }
}

#[derive(Serialize)]
struct Edge {
    source: Node,
    target: Node,
    r#type: String,
    local_name_gen: String,
}

impl Item for Edge {
    type Native = NativeEdge;

    unsafe fn read(row: &NativeEdge, encodings: usize) -> Option<Self> {
        // SAFETY: The store lends these strings for the callback.
        unsafe {
            Some(Self {
                source: Node::read(&row.source, encodings)?,
                target: Node::read(&row.target, encodings)?,
                r#type: identity(row.edge_type, encodings)?,
                local_name_gen: identity(row.local_name_gen, encodings)?,
            })
        }
    }
}

struct Set<T> {
    items: Vec<T>,
    encoded_bytes: usize,
    budget_exhausted: bool,
}

impl<T: Item> Set<T> {
    fn new() -> Self {
        Self {
            items: Vec::new(),
            encoded_bytes: "[]".len(),
            budget_exhausted: false,
        }
    }

    /// # Safety
    /// `row` is a live row whose strings are live.
    unsafe fn push(
        &mut self,
        row: *const T::Native,
        limit: usize,
    ) -> Option<()> {
        if self.items.len() >= limit || self.budget_exhausted {
            return Some(());
        }
        // The budget counts an item encoded once. The reply then encodes the
        // chosen items again, so a reserved prefix such as "@bytes:" gets two
        // "@utf8:" prefixes. Clients see that form today.
        // SAFETY: The caller supplies a live row.
        let (once, twice) = unsafe { (T::read(&*row, 1)?, T::read(&*row, 2)?) };
        let bytes = self.encoded_bytes
            + usize::from(!self.items.is_empty())
            + to_json(&once)?.count_bytes();
        if bytes > SET_BYTE_BUDGET {
            self.budget_exhausted = true;
            return Some(());
        }
        self.encoded_bytes = bytes;
        self.items.push(twice);
        Some(())
    }

    fn finish(self, total: u64, limit: usize) -> SetBody<T> {
        let returned = self.items.len();
        let truncated = total > returned as u64;
        let mut truncation_reasons = Vec::new();
        if truncated && returned >= limit {
            truncation_reasons.push("limit");
        }
        if truncated && self.budget_exhausted {
            truncation_reasons.push("encoded_byte_budget");
        }
        SetBody {
            items: self.items,
            returned,
            total,
            truncated,
            truncation_reasons,
        }
    }
}

#[derive(Serialize)]
struct SetBody<T> {
    items: Vec<T>,
    returned: usize,
    total: u64,
    truncated: bool,
    truncation_reasons: Vec<&'static str>,
}

#[derive(Serialize)]
struct Changes<T> {
    added: SetBody<T>,
    removed: SetBody<T>,
}

#[derive(Serialize)]
struct Project {
    project: String,
    generation: String,
    index_mode: String,
    node_count: i64,
    edge_count: i64,
}

#[derive(Serialize)]
struct Limits {
    limit: usize,
    scan_limit: u64,
    encoded_byte_budget: usize,
}

#[derive(Serialize)]
struct Comparison {
    schema_version: u32,
    base: Project,
    target: Project,
    nodes: Changes<Node>,
    edges: Changes<Edge>,
    limits: Limits,
}

struct Collector<'a> {
    request: &'a Request<'a>,
    limit: usize,
    nodes_added: Set<Node>,
    nodes_removed: Set<Node>,
    edges_added: Set<Edge>,
    edges_removed: Set<Edge>,
}

unsafe extern "C" fn on_node(
    context: *mut c_void,
    added: bool,
    row: *const NativeNode,
) -> bool {
    // SAFETY: The comparison passes its collector and lends one live row.
    unsafe {
        let all = &mut *context.cast::<Collector<'_>>();
        let set = if added {
            &mut all.nodes_added
        } else {
            &mut all.nodes_removed
        };
        set.push(row, all.limit).is_some()
    }
}

unsafe extern "C" fn on_edge(
    context: *mut c_void,
    added: bool,
    row: *const NativeEdge,
) -> bool {
    // SAFETY: The comparison passes its collector and lends one live row.
    unsafe {
        let all = &mut *context.cast::<Collector<'_>>();
        let set = if added {
            &mut all.edges_added
        } else {
            &mut all.edges_removed
        };
        set.push(row, all.limit).is_some()
    }
}

unsafe extern "C" fn cancelled(context: *mut c_void) -> bool {
    // SAFETY: The comparison passes its live collector.
    unsafe { (*context.cast::<Collector<'_>>()).request.cancelled() }
}

#[repr(C)]
struct NativeProject {
    generation: [c_char; 128],
    index_mode: [c_char; 32],
    node_count: i64,
    edge_count: i64,
}

#[repr(C)]
struct NativeComparison {
    base: NativeProject,
    target: NativeProject,
    nodes_added: u64,
    nodes_removed: u64,
    edges_added: u64,
    edges_removed: u64,
}

// Keep in sync with the graph tool ABI assertions in tests/test_mcp.c.
#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::{offset_of, size_of};

    assert!(size_of::<NativeNode>() == 24);
    assert!(size_of::<NativeEdge>() == 64);
    assert!(offset_of!(NativeEdge, edge_type) == 48);
    assert!(size_of::<NativeProject>() == 176);
    assert!(offset_of!(NativeProject, node_count) == 160);
    assert!(size_of::<NativeComparison>() == 384);
    assert!(offset_of!(NativeComparison, nodes_added) == 352);
};

impl NativeProject {
    fn body(&self, name: &CStr) -> Option<Project> {
        // SAFETY: The store terminates both arrays with snprintf.
        unsafe {
            Some(Project {
                project: encoded(name)?,
                generation: identity(self.generation.as_ptr(), 1)?,
                index_mode: identity(self.index_mode.as_ptr(), 1)?,
                node_count: self.node_count,
                edge_count: self.edge_count,
            })
        }
    }
}

fn compare(request: &Request<'_>) -> Result<CString, Failure> {
    let options = Options::decode(request.arguments)?;
    if request.cancelled() {
        return Err(REQUEST_CANCELLED);
    }
    let base = request.open_store(&options.base).ok_or(failure(
        "project_not_indexed",
        "base project is not indexed",
    ))?;
    let target = request.open_store(&options.target).ok_or(failure(
        "project_not_indexed",
        "target project is not indexed",
    ))?;

    let mut all = Collector {
        request,
        limit: options.limit,
        nodes_added: Set::new(),
        nodes_removed: Set::new(),
        edges_added: Set::new(),
        edges_removed: Set::new(),
    };
    // SAFETY: The struct holds only integers, for which zero is valid.
    let mut totals: NativeComparison = unsafe { std::mem::zeroed() };
    // SAFETY: Both stores and the collector outlive this synchronous call, and
    // the callbacks have the types C declares.
    let status = unsafe {
        ffi_output::written(&totals, 1);
        cbm_store_compare_graphs(
            base.as_ptr(),
            c_str(&options.base),
            target.as_ptr(),
            c_str(&options.target),
            options.scan_limit,
            cancelled,
            on_node,
            on_edge,
            (&raw mut all).cast(),
            &mut totals,
        )
    };
    match status {
        OK => {}
        CANCELLED => return Err(REQUEST_CANCELLED),
        NOT_FOUND => {
            return Err(failure(
                "project_not_indexed",
                "project is not indexed",
            ));
        }
        SCAN_LIMIT => {
            return Err(failure(
                "scan_limit_exceeded",
                "combined graph rows exceed scan_limit",
            ));
        }
        CALLBACK_ERR => return Err(ALLOCATION_FAILED),
        _ => {
            return Err(failure(
                "query_failed",
                "graph comparison query failed",
            ));
        }
    }

    let limit = options.limit;
    let body = Comparison {
        schema_version: 1,
        base: totals.base.body(&options.base).ok_or(ALLOCATION_FAILED)?,
        target: totals
            .target
            .body(&options.target)
            .ok_or(ALLOCATION_FAILED)?,
        nodes: Changes {
            added: all.nodes_added.finish(totals.nodes_added, limit),
            removed: all.nodes_removed.finish(totals.nodes_removed, limit),
        },
        edges: Changes {
            added: all.edges_added.finish(totals.edges_added, limit),
            removed: all.edges_removed.finish(totals.edges_removed, limit),
        },
        limits: Limits {
            limit,
            scan_limit: options.scan_limit,
            encoded_byte_budget: SET_BYTE_BUDGET,
        },
    };
    if request.cancelled() {
        return Err(REQUEST_CANCELLED);
    }
    to_json(&body).ok_or(failure(
        "allocation_failed",
        "could not serialize comparison result",
    ))
}

/// # Safety
/// The dispatcher passes its live server and a terminated argument string.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_mcp_compare_graphs(
    server: *mut c_void,
    arguments: *const c_char,
) -> *mut c_char {
    // SAFETY: The dispatcher keeps both alive for this call.
    unsafe {
        serve(server, arguments, c"compare_graphs failed", |request| {
            match compare(request) {
                Ok(body) => Reply::text(&body),
                Err(failure) => failure.reply(),
            }
        })
    }
}

type OnNode = unsafe extern "C" fn(*mut c_void, bool, *const NativeNode) -> bool;
type OnEdge = unsafe extern "C" fn(*mut c_void, bool, *const NativeEdge) -> bool;

unsafe extern "C" {
    fn cbm_store_compare_graphs(
        base_store: *mut c_void,
        base_project: *const c_char,
        target_store: *mut c_void,
        target_project: *const c_char,
        scan_limit: u64,
        cancel: unsafe extern "C" fn(*mut c_void) -> bool,
        on_node: OnNode,
        on_edge: OnEdge,
        context: *mut c_void,
        out: *mut NativeComparison,
    ) -> c_int;
}
