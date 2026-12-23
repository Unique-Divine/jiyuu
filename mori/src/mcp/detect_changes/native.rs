//! Reads through the C store, and the C functions that the tool calls.

use crate::ffi_output::{self, c_str};
use crate::git_diff::ChangedHunk;
use crate::mcp_impact_graph::{
    Hit, ImpactWalk, Node, Store as StoreHandle, StoreRows, WalkPolicy,
    cbm_impact_walk_close, cbm_impact_walk_count, cbm_impact_walk_hits,
    cbm_impact_walk_run, cbm_store_free_nodes, view,
};
use crate::request::{
    Arguments, Request, Store, boolean, integer, lend, optional, string,
};
use crate::test_impact_cli::{NativeResult, SelectRequest, select_tests};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::{NonNull, null, null_mut};

use super::arguments::{Walk as WalkArguments, bounded};

/// Rows that the depth-bounded traversal returns at most.
const MAX_VISITED: c_int = 5000;

type Text = *const c_char;

/// What the graph stage reads.
pub(super) struct GraphRequest<'a> {
    /// The project's open store.
    pub(super) store: *mut c_void,
    pub(super) project: &'a CStr,
    pub(super) files: &'a [CString],
    pub(super) hunks: &'a [ChangedHunk],
    /// `None` keeps the tests among the seeds.
    pub(super) product_config: Option<&'a TestConfig>,
    pub(super) list_seeds: bool,
    pub(super) want_symbols: bool,
    pub(super) direction: &'a CStr,
    pub(super) depth: c_int,
    /// `None` for the depth-bounded CALLS traversal.
    pub(super) walk: Option<&'a WalkArguments>,
}

impl GraphRequest<'_> {
    pub(super) fn nodes(&self, file: &CStr) -> Result<StoreRows<Node>, ()> {
        StoreRows::read(cbm_store_free_nodes, |rows, count| {
            // SAFETY: The store is open, C reads the terminated strings and
            // writes both out parameters.
            unsafe {
                cbm_store_find_nodes_by_file(
                    self.store.cast(),
                    c_str(self.project),
                    c_str(file),
                    rows,
                    count,
                )
            }
        })
    }

    pub(super) fn traverse(&self, seeds: &[i64]) -> Result<Impact, ()> {
        if seeds.is_empty() || !self.want_symbols {
            return Ok(Impact::default());
        }
        let (seeds, count) = lend(seeds);
        let Some(arguments) = self.walk else {
            let mut result = Traversal::default();
            let mut saturated = false;
            // A failed scan can publish rows, and the answer has always shown
            // them.
            // SAFETY: C reads the lent seeds and fills both outputs, and the
            // result owns what C allocated.
            unsafe {
                cbm_store_bfs_multi(
                    self.store.cast(),
                    seeds,
                    count,
                    c_str(self.direction),
                    null(),
                    0,
                    self.depth,
                    MAX_VISITED,
                    &mut result,
                    &mut saturated,
                )
            };
            return Ok(Impact::Bounded(result, saturated));
        };
        let types: Vec<_> =
            arguments.types.iter().map(|name| c_str(name)).collect();
        let (edge_types, edge_type_count) = lend(&types);
        let policy = WalkPolicy {
            project: c_str(self.project),
            edge_types,
            edge_type_count,
            follow_routes: false,
            follow_variant_keys: false,
            max_hops: if arguments.fixpoint { 0 } else { self.depth },
        };
        let mut walk = null_mut();
        // SAFETY: C copies the policy, and the guard closes the walk.
        let opened = unsafe {
            cbm_impact_walk_open(
                self.store.cast(),
                ffi_output::lend(&policy),
                &mut walk,
            )
        };
        if opened != 0 {
            return Err(());
        }
        let walk = Walk(walk);
        // SAFETY: C reads the lent seeds.
        if unsafe { cbm_impact_walk_run(walk.0, seeds, count) } != 0 {
            return Err(());
        }
        // SAFETY: The walk owns its hits until it is closed.
        let hits = unsafe {
            view(
                cbm_impact_walk_hits(walk.0),
                cbm_impact_walk_count(walk.0) as usize,
            )
        };
        let mut rows = WalkRows(Vec::new());
        for hit in hits.iter().filter(|hit| hit.hop != 0) {
            let mut node = Node::default();
            // SAFETY: C fills the node, and the rows free its fields.
            let found = unsafe {
                cbm_store_find_node_by_id(self.store.cast(), hit.id, &mut node)
            };
            if found != 0 {
                return Err(());
            }
            rows.0.push(NodeHop { node, hop: hit.hop });
        }
        Ok(Impact::Walk(rows, walk))
    }
}

#[repr(C)]
pub(crate) struct NodeHop {
    pub(crate) node: Node,
    pub(super) hop: c_int,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct Traversal {
    root: Node,
    visited: *mut NodeHop,
    visited_count: c_int,
    edges: *mut c_void,
    edge_count: c_int,
    truncated: bool,
    edges_truncated: bool,
}

impl Traversal {
    pub(crate) fn rows(&self) -> &[NodeHop] {
        // SAFETY: Native BFS populated this result, and Drop frees it.
        unsafe { view(self.visited, self.visited_count as usize) }
    }
}

impl Drop for Traversal {
    fn drop(&mut self) {
        // SAFETY: Native BFS populated this result and owns its allocations.
        unsafe { cbm_store_traverse_free(self) };
    }
}

pub(super) struct WalkRows(Vec<NodeHop>);

impl Drop for WalkRows {
    fn drop(&mut self) {
        // Only the fields in each row were allocated by C.
        for row in &mut self.0 {
            unsafe { cbm_node_free_fields(&mut row.node) };
        }
    }
}

pub(super) struct Walk(*mut ImpactWalk);

impl Drop for Walk {
    fn drop(&mut self) {
        unsafe { cbm_impact_walk_close(self.0) };
    }
}

#[derive(Default)]
pub(super) enum Impact {
    #[default]
    Empty,
    Bounded(Traversal, bool),
    Walk(WalkRows, Walk),
}

impl Impact {
    pub(super) fn rows(&self) -> &[NodeHop] {
        match self {
            Self::Empty => &[],
            Self::Bounded(result, _) => result.rows(),
            Self::Walk(rows, _) => &rows.0,
        }
    }

    pub(super) fn saturated(&self) -> bool {
        matches!(self, Self::Bounded(_, true))
    }

    /// The parent that led the walk to node `id`, and the edge type between
    /// them. Both are empty for a node that the walk does not know.
    pub(super) fn via(&self, id: i64) -> (&CStr, &CStr) {
        let Self::Walk(_, walk) = self else {
            return (c"", c"");
        };
        // SAFETY: The walk owns the hit and its strings until it is closed.
        let hit = |id| unsafe { cbm_impact_walk_hit(walk.0, id).as_ref() };
        let reached = hit(id);
        let parent = reached.and_then(|reached| hit(reached.via_id));
        // SAFETY: As above.
        let text = |text| unsafe { optional(text) }.unwrap_or(c"");
        (
            text(parent.map_or(null(), |hit| hit.qualified_name)),
            text(reached.map_or(null(), |hit| hit.via_edge)),
        )
    }
}

unsafe extern "C" {
    fn cbm_store_find_nodes_by_file(
        store: *mut StoreHandle,
        project: Text,
        file: Text,
        rows: *mut *mut Node,
        count: *mut c_int,
    ) -> c_int;
    fn cbm_store_find_node_by_id(
        store: *mut StoreHandle,
        id: i64,
        out: *mut Node,
    ) -> c_int;
    fn cbm_store_bfs_multi(
        store: *mut StoreHandle,
        seeds: *const i64,
        count: c_int,
        direction: Text,
        types: *const Text,
        type_count: c_int,
        depth: c_int,
        limit: c_int,
        out: *mut Traversal,
        saturated: *mut bool,
    ) -> c_int;
    fn cbm_store_traverse_free(result: *mut Traversal);
    fn cbm_node_free_fields(node: *mut Node);
    fn cbm_impact_walk_open(
        store: *mut StoreHandle,
        policy: *const WalkPolicy,
        out: *mut *mut ImpactWalk,
    ) -> c_int;
    fn cbm_impact_walk_hit(walk: *const ImpactWalk, id: i64) -> *const Hit;
    fn cbm_test_config_load(path: Text, optional: bool) -> *mut c_void;
    fn cbm_test_config_digest(config: *const c_void) -> Text;
    fn cbm_test_config_is_test_file(config: *const c_void, file: Text) -> bool;
    fn cbm_test_config_free(config: *mut c_void);
    fn cbm_store_generation(
        store: *mut c_void,
        out: *mut c_char,
        size: usize,
    ) -> c_int;
    fn cbm_mcp_clamp_depth(depth: c_int, tool: Text) -> c_int;
    fn cbm_mcp_repo_path_is_absolute(path: Text) -> bool;
    fn cbm_mcp_run_shell_command_cancellable(
        server: *mut c_void,
        command: Text,
        output_path: *mut c_char,
        result: *mut ProcessResult,
    ) -> c_int;
    #[cfg(feature = "native-engine-test-seams")]
    fn cbm_mcp_run_snapshot_read_test_hook(
        server: *mut c_void,
        path: Text,
    ) -> bool;
    fn cbm_path_info_utf8(path: Text, info: *mut PathInfo) -> c_int;
    fn cbm_fopen(path: Text, mode: Text) -> *mut libc::FILE;
    fn cbm_unlink(path: Text) -> c_int;
    fn cbm_resolve_cache_dir() -> Text;
    fn cbm_mkdir_p(path: Text, mode: c_int) -> bool;
    fn cbm_now_ms() -> u64;
    fn cbm_log(level: c_int, message: Text, ...);
}

/// The project configuration that says which files are tests.
pub(super) struct TestConfig(NonNull<c_void>);

impl TestConfig {
    /// `None` when the file is not a valid configuration. An absent file is
    /// valid only when it is `optional`.
    pub(super) fn load(path: &CStr, optional: bool) -> Option<Self> {
        // SAFETY: C reads the path and returns an object this guard owns.
        NonNull::new(unsafe { cbm_test_config_load(c_str(path), optional) })
            .map(Self)
    }

    pub(super) fn digest(&self) -> &CStr {
        // SAFETY: The configuration owns the terminated digest.
        unsafe { CStr::from_ptr(cbm_test_config_digest(self.0.as_ptr())) }
    }

    pub(super) fn is_test_file(&self, file: &CStr) -> bool {
        // SAFETY: C reads the live configuration and the path.
        unsafe { cbm_test_config_is_test_file(self.0.as_ptr(), c_str(file)) }
    }
}

impl Drop for TestConfig {
    fn drop(&mut self) {
        // SAFETY: This guard is the only owner.
        unsafe { cbm_test_config_free(self.0.as_ptr()) };
    }
}

/// Whether the properties of a definition mark it as a test.
pub(super) fn is_test(node: &Node) -> bool {
    // SAFETY: The store row owns its properties.
    let Some(properties) = (unsafe { optional(node.properties_json) }) else {
        return false;
    };
    let properties = Arguments::parse(properties).unwrap_or_default();
    let role = properties.get("test_role").and_then(string);
    properties.get("is_test").is_some_and(|value| {
        boolean(value) == Some(true) || integer(value) == Some(1)
    }) || matches!(role.as_deref(), Some("case" | "suite" | "helper"))
}

/// The same rule for C callers. The test selection of `test_impact.c` may use
/// it, but nothing in C calls it now.
///
/// # Safety
/// `node` is a live store row.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_detect_seed_is_test(node: *const Node) -> bool {
    // SAFETY: The caller passes a live row.
    is_test(unsafe { &*node })
}

pub(super) fn in_hunks(node: &Node, hunks: &[ChangedHunk], file: &CStr) -> bool {
    hunks.iter().any(|hunk| {
        node.start_line <= hunk.end_line
            && node.end_line >= hunk.start_line
            && CStr::from_bytes_until_nul(&hunk.path) == Ok(file)
    })
}

// Existing native tests call the same predicate as production.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_detect_node_in_hunks(
    node: *const Node,
    hunks: *const ChangedHunk,
    hunk_count: c_int,
    file: Text,
) -> bool {
    if hunk_count <= 0 {
        return false;
    }
    // SAFETY: C passes a live node, hunk array and terminated path.
    in_hunks(
        unsafe { &*node },
        unsafe { view(hunks, hunk_count as usize) },
        unsafe { CStr::from_ptr(file) },
    )
}

/// The generation of the graph, or `None` when its metadata is damaged.
pub(super) fn generation(store: &Store<'_>) -> Option<CString> {
    let mut text = [0_u8; 96];
    // SAFETY: C writes a terminated string within the buffer.
    let status = unsafe {
        cbm_store_generation(
            store.as_ptr(),
            ffi_output::lend_mut(&mut text).cast(),
            text.len(),
        )
    };
    let text = CStr::from_bytes_until_nul(&text).ok()?;
    (status == 0).then(|| text.to_owned())
}

/// `depth` within the configured maximum. A larger one is logged.
pub(super) fn clamp_depth(depth: c_int) -> c_int {
    // SAFETY: C reads the terminated tool name.
    unsafe { cbm_mcp_clamp_depth(depth, c_str(c"detect_changes")) }
}

pub(super) fn is_absolute(path: &CStr) -> bool {
    // SAFETY: C reads the terminated path.
    unsafe { cbm_mcp_repo_path_is_absolute(c_str(path)) }
}

pub(super) fn log_hunk_limit() {
    const INFO: c_int = 1;
    // SAFETY: The arguments are terminated strings, and NULL ends them.
    unsafe {
        cbm_log(
            INFO,
            c_str(c"detect_changes.hunks"),
            c_str(c"action"),
            c_str(c"scoping_disabled"),
            c_str(c"reason"),
            c_str(c"hunk_cap_reached"),
            null::<c_char>(),
        );
    }
}

/// Why a git command has no output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Failure {
    /// The request was cancelled.
    Cancelled,
    /// The child did not start or could not be contained.
    Child,
    /// The command exited with an error.
    Command,
}

/// `cbm_proc_result_t` in `src/foundation/subprocess.h`.
#[repr(C)]
#[derive(Default)]
struct ProcessResult {
    outcome: c_int,
    exit_code: c_int,
    term_signal: c_int,
    cancellation_requested: bool,
    forced: bool,
    tree_quiesced: bool,
    supervision_failed: bool,
    job_memory_limit_bytes: usize,
    peak_job_memory_bytes: usize,
    job_memory_available: bool,
}

/// The file that a child writes its output to. It is removed on drop.
struct OutputFile([u8; 2048]);

impl OutputFile {
    fn path(&self) -> &CStr {
        CStr::from_bytes_until_nul(&self.0).expect("C terminates the path")
    }
}

impl Drop for OutputFile {
    fn drop(&mut self) {
        if !self.path().is_empty() {
            // SAFETY: C reads the terminated path.
            unsafe { cbm_unlink(c_str(self.path())) };
        }
    }
}

/// Run a shell command as a supervised child and return all it printed.
pub(super) fn run(
    request: &Request<'_>,
    command: &CStr,
) -> Result<Vec<u8>, Failure> {
    let mut output = OutputFile([0; 2048]);
    let mut result = ProcessResult::default();
    // SAFETY: C reads the command, writes a terminated path within the buffer
    // and fills the result.
    let status = unsafe {
        cbm_mcp_run_shell_command_cancellable(
            request.server(),
            c_str(command),
            ffi_output::lend_mut(&mut output.0).cast(),
            ffi_output::lend_mut(&mut result),
        )
    };
    if result.cancellation_requested || request.cancelled() {
        return Err(Failure::Cancelled);
    }
    if status != 0 {
        return Err(Failure::Child);
    }
    if result.exit_code != 0 {
        return Err(Failure::Command);
    }
    let mut file = File::open(output.path()).ok_or(Failure::Command)?;
    let mut text = Vec::new();
    let mut buffer = vec![0; 16 * 1024];
    loop {
        let count = file.read(&mut buffer);
        if count == 0 {
            // A partial list of paths would read as a small change.
            return if file.failed() {
                Err(Failure::Command)
            } else {
                Ok(text)
            };
        }
        text.extend(&buffer[..count]);
    }
}

/// A file that C opened, so that a path means the same on every platform.
pub(super) struct File(NonNull<libc::FILE>);

impl File {
    pub(super) fn open(path: &CStr) -> Option<Self> {
        // SAFETY: C reads both strings and returns a stream this guard owns.
        NonNull::new(unsafe { cbm_fopen(c_str(path), c_str(c"rb")) }).map(Self)
    }

    /// The number of bytes read, 0 at the end and after an error.
    pub(super) fn read(&mut self, buffer: &mut [u8]) -> usize {
        // SAFETY: The stream is open, and C writes within the buffer.
        unsafe {
            libc::fread(
                buffer.as_mut_ptr().cast(),
                1,
                buffer.len(),
                self.0.as_ptr(),
            )
        }
    }

    pub(super) fn failed(&self) -> bool {
        // SAFETY: The stream is open.
        unsafe { libc::ferror(self.0.as_ptr()) != 0 }
    }
}

impl Drop for File {
    fn drop(&mut self) {
        // SAFETY: This is the only close of the stream.
        unsafe { libc::fclose(self.0.as_ptr()) };
    }
}

/// `cbm_path_info_t`, which describes a link and not its target.
#[repr(C)]
#[derive(Default)]
pub(super) struct PathInfo {
    pub(super) is_regular: bool,
    pub(super) is_directory: bool,
    pub(super) is_symlink: bool,
    pub(super) size: i64,
    pub(super) mtime_ns: i64,
}

pub(super) enum Metadata {
    Known(PathInfo),
    Absent,
    Unavailable,
}

pub(super) fn metadata(path: &CStr) -> Metadata {
    const ABSENT: c_int = -2;
    let mut info = PathInfo::default();
    // SAFETY: C reads the path and fills the live output.
    match unsafe { cbm_path_info_utf8(c_str(path), &mut info) } {
        0 => Metadata::Known(info),
        ABSENT => Metadata::Absent,
        _ => Metadata::Unavailable,
    }
}

/// Tests can refuse to open a changed file.
#[cfg(feature = "native-engine-test-seams")]
pub(super) fn may_read(request: &Request<'_>, path: &CStr) -> bool {
    // SAFETY: C passes the terminated path to the server's hook.
    unsafe { cbm_mcp_run_snapshot_read_test_hook(request.server(), c_str(path)) }
}

#[cfg(not(feature = "native-engine-test-seams"))]
pub(super) fn may_read(_: &Request<'_>, _: &CStr) -> bool {
    true
}

/// Select the tests for the change since `base`, as the JSON of the reply.
pub(super) fn test_impact(
    root: &CStr,
    base: &CStr,
    config: Option<&CStr>,
) -> Result<CString, CString> {
    const LIMIT_MS: u64 = 30 * 60 * 1000;
    // SAFETY: C returns a terminated path that lives until the next call on
    // this thread.
    let cache = unsafe { optional(cbm_resolve_cache_dir()) }.unwrap_or(c"");
    let work = bounded([cache.to_bytes(), b"/test-impact"].concat(), 4096);
    // SAFETY: C reads the terminated path.
    if !unsafe { cbm_mkdir_p(c_str(&work), 0o700) } {
        return Err(c"test_impact_failed: no private work directory".into());
    }
    let mut request = SelectRequest::default();
    request.repo_root = c_str(root);
    request.base_ref = c_str(base);
    request.work_parent = c_str(&work);
    request.config_path = config.map_or(null(), c_str);
    // SAFETY: C reads the clock.
    request.deadline_ms = unsafe { cbm_now_ms() } + LIMIT_MS;
    // SAFETY: The strings of the request live until the call returns.
    let (status, result, note) = unsafe { select_tests(&request) };
    if status != 0 {
        let colon = if note.is_empty() { "" } else { ": " };
        let mut text =
            format!("test_impact_failed: status {status}{colon}").into_bytes();
        text.extend(note.to_bytes());
        return Err(bounded(text, 1024));
    }
    result
        .as_ref()
        .and_then(NativeResult::json)
        .and_then(|json| {
            CString::new([b"{\"test_impact\":", json, b"}"].concat()).ok()
        })
        .ok_or_else(|| c"test_impact_failed: out of memory".into())
}
