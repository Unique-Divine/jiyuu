//! Native request lifetime, memory accounting and grouping callbacks.
use super::super::{
    GroupRow, Partition, mori_architecture_dependencies,
    mori_architecture_partition, mori_architecture_rank,
    mori_architecture_select_paths, mori_architecture_snapshot,
    mori_architecture_sort_paths,
};
use super::*;
use std::{
    cell::RefCell,
    ffi::{c_char, c_void},
    ptr,
};
type Handle = *mut c_void;

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(crate) struct Options {
    pub nodes: i32,
    pub edges: i32,
    pub components: i32,
    pub dependencies: i32,
    pub paths: i32,
    pub depth: i32,
    pub targets: i32,
    pub corridor_nodes: i32,
    pub corridor_edges: i32,
    pub entry: i64,
    pub target: i64,
    pub evidence: bool,
    pub deadline: u64,
    pub(crate) cancel: Option<unsafe extern "C" fn(Handle) -> bool>,
    pub(crate) context: Handle,
}
impl Options {
    fn bound(&mut self) {
        for (value, default, max) in [
            (&mut self.nodes, 100000, 250000),
            (&mut self.edges, 500000, 1000000),
            (&mut self.components, 256, 512),
            (&mut self.dependencies, 2048, 4096),
            (&mut self.paths, 12, 32),
            (&mut self.depth, 10, 16),
            (&mut self.targets, 256, 1024),
            (&mut self.corridor_nodes, 1024, 4096),
            (&mut self.corridor_edges, 4096, 16384),
        ] {
            *value = if *value <= 0 {
                default
            } else {
                (*value).min(max)
            };
        }
    }
}
pub(super) struct Control {
    pub options: Options,
    pub started: u64,
    pub expired: Cell<bool>,
    pub cancelled: Cell<bool>,
}
impl Control {
    pub fn stopped(&self) -> bool {
        // SAFETY: The callback context is borrowed for this synchronous request.
        if self
            .options
            .cancel
            .is_some_and(|f| unsafe { f(self.options.context) })
        {
            self.cancelled.set(true);
        }
        if now() >= self.options.deadline {
            self.expired.set(true);
        }
        self.cancelled.get() || self.expired.get()
    }
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_get_db(s: Handle) -> *mut rusqlite::ffi::sqlite3;
    fn cbm_now_ms() -> u64;
    fn cbm_alloc(class: i32, n: usize) -> Handle;
    fn cbm_mem_class_add_external(class: i32, n: usize);
    fn cbm_mem_class_remove_external(class: i32, n: usize);
    fn cbm_mem_class_flush_thread();
}
pub(super) fn now() -> u64 {
    // SAFETY: The clock takes no arguments and retains no state from the request.
    unsafe { cbm_now_ms() }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_architecture_scratch_add(bytes: usize) {
    // SAFETY: ScratchBytes accounts only for successful allocations.
    unsafe { cbm_mem_class_add_external(0, bytes) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_architecture_scratch_remove(bytes: usize) {
    // SAFETY: Drop releases the original charge on this thread after publishing the peak.
    unsafe {
        cbm_mem_class_flush_thread();
        cbm_mem_class_remove_external(0, bytes)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_architecture_directory_written(
    p: *const u8,
    n: usize,
) {
    // SAFETY: The grouping algorithm supplies an initialized path prefix.
    unsafe { crate::ffi_output::written(p, n) }
}

struct Request<'a> {
    db: &'a Connection,
    project: &'a CStr,
    control: Control,
    output: RefCell<Option<Vec<u8>>>,
    groups: RefCell<Vec<Group>>,
}
unsafe extern "C" fn poll(p: Handle) -> bool {
    // SAFETY: Snapshot and partition callbacks borrow this live request.
    unsafe { &*p.cast::<Request<'_>>() }.control.stopped()
}
unsafe extern "C" fn run(p: Handle) -> i32 {
    // SAFETY: Only the snapshot callback writes output. Poll reads just control.
    let request = unsafe { &*p.cast::<Request<'_>>() };
    let mut graph = Graph::new(request.db, request.project, &request.control);
    graph.context = p;
    match graph.response() {
        Ok(bytes) => {
            *request.output.borrow_mut() = Some(bytes);
            0
        }
        Err(rc) => rc,
    }
}

unsafe extern "C" fn group(
    p: Handle,
    row: *const GroupRow,
    _: usize,
    _: usize,
) -> bool {
    // SAFETY: Grouping lends both terminated strings until the callback returns.
    unsafe {
        let request = &*p.cast::<Request<'_>>();
        let r = &*row;
        request.groups.borrow_mut().push(Group {
            id: CStr::from_ptr(r.id).to_string_lossy().into_owned(),
            label: CStr::from_ptr(r.label).to_string_lossy().into_owned(),
            components: r.components,
            members: r.members,
            files: r.files,
            test: r.test,
        });
    }
    true
}

impl Graph<'_> {
    pub(super) fn partition(&mut self) -> Result<()> {
        let mut input = Partition {
            nodes: self.nodes.as_mut_ptr(),
            edges: self.edges.as_ptr(),
            components: self.components.as_mut_ptr(),
            node_count: self.nodes.len() as i32,
            edge_count: self.edges.len() as i32,
            component_count: 0,
            accounted: 0,
            grouping_depth: 0,
            relationship_edges: 0,
            text_bytes: self.text,
            text_budget: TEXT,
        };
        // SAFETY: Loaded nodes own live names, endpoints are valid, and components
        // has one writable slot per node. Neither callback touches those arrays.
        let rc = unsafe {
            mori_architecture_partition(&mut input, self.context, poll, group)
        };
        if rc == TEXT_LIMIT {
            self.limited = Some(TEXT_WARNING);
        }
        if rc != 0 {
            return Err(rc);
        }
        self.components.truncate(input.component_count as usize);
        self.accounted = input.accounted;
        self.grouping_depth = input.grouping_depth;
        self.relationships = input.relationship_edges;
        // SAFETY: The request lives until the snapshot and all grouping callbacks return.
        let request = unsafe { &*self.context.cast::<Request<'_>>() };
        self.groups = request.groups.take();
        Ok(())
    }
    pub(super) fn rank(&mut self) -> Result<i32> {
        // SAFETY: All components are initialized and exclusively borrowed.
        let n = unsafe {
            mori_architecture_rank(
                self.components.as_mut_ptr(),
                self.components.len() as i32,
                self.control.options.components,
            )
        };
        if n < 0 { Err(ERROR) } else { Ok(n) }
    }
    pub(super) fn dependencies(
        &self,
        overview: bool,
    ) -> Result<ScratchVec<Dependency>> {
        let mut deps = reserved(self.edges.len())?;
        // SAFETY: Each valid edge yields at most one row and the helper returns
        // the exact length of the initialized prefix.
        unsafe {
            let n = mori_architecture_dependencies(
                self.nodes.as_ptr(),
                self.edges.as_ptr(),
                self.edges.len() as i32,
                self.components.as_ptr(),
                overview,
                deps.as_mut_ptr(),
            );
            deps.set_len(n as usize);
        }
        Ok(deps)
    }
    pub(super) fn select(
        &self,
        candidates: &mut [PathCandidate],
        limit: usize,
    ) -> Result<ScratchVec<i32>> {
        let mut first = filled(self.nodes.len(), -1)?;
        let mut selected = filled(limit, 0)?;
        // SAFETY: Each first hop indexes a loaded node and output holds limit IDs.
        unsafe {
            mori_architecture_sort_paths(
                candidates.as_mut_ptr(),
                candidates.len() as i32,
            );
            let n = mori_architecture_select_paths(
                candidates.as_ptr(),
                candidates.len() as i32,
                limit as i32,
                first.as_mut_ptr(),
                first.len() as i32,
                selected.as_mut_ptr(),
            );
            selected.truncate(n as usize);
        }
        Ok(selected)
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_architecture_projection(
    store: Handle,
    project: *const c_char,
    options: *const Options,
    out: *mut *mut c_char,
) -> i32 {
    if store.is_null() || project.is_null() || out.is_null() {
        return ERROR;
    }
    // SAFETY: Inputs are borrowed until the synchronous snapshot returns.
    // The wrapper never closes the store's SQLite handle.
    unsafe {
        let project = CStr::from_ptr(project);
        if project.is_empty() {
            return ERROR;
        }
        crate::ffi_output::write(out, ptr::null_mut());
        let raw = cbm_store_get_db(store);
        if raw.is_null() {
            return ERROR;
        }
        let Ok(db) = Connection::from_handle(raw) else {
            return ERROR;
        };
        let mut o = options.as_ref().copied().unwrap_or_default();
        if o.entry < 0 || o.target < 0 || o.target != 0 && o.entry == 0 {
            return ERROR;
        }
        o.bound();
        let started = now();
        if o.deadline == 0 {
            o.deadline = started + 5000;
        }
        let request = Request {
            db: &db,
            project,
            control: Control {
                options: o,
                started,
                expired: Cell::new(false),
                cancelled: Cell::new(false),
            },
            output: RefCell::default(),
            groups: RefCell::default(),
        };
        if request.control.stopped() {
            return if request.control.cancelled.get() {
                -3
            } else {
                TEXT_LIMIT
            };
        }
        let rc = mori_architecture_snapshot(
            raw,
            ptr::from_ref(&request).cast_mut().cast(),
            poll,
            run,
        );
        if request.control.cancelled.get() {
            return -3;
        }
        if rc != 0 {
            return rc;
        }
        let Some(bytes) = request.output.into_inner() else {
            return ERROR;
        };
        let data = cbm_alloc(0, bytes.len() + 1).cast::<u8>();
        if data.is_null() {
            return ERROR;
        }
        ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
        *data.add(bytes.len()) = 0;
        crate::ffi_output::written(data, bytes.len() + 1);
        crate::ffi_output::write(out, data.cast());
    }
    0
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "architecture_projection_test.rs"]
mod architecture_projection;
