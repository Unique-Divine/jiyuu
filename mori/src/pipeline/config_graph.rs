//! Native graph reads and CONFIGURES writes shared by the config passes.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::null;
use std::slice;

use crate::native_graph_buffer::{
    Edge, Node, cbm_gbuf_find_by_id, cbm_gbuf_find_by_label,
    cbm_gbuf_find_by_qn, cbm_gbuf_find_edges_by_type, cbm_gbuf_insert_edge,
};

pub(super) struct Graph(*mut c_void);

impl Graph {
    /// # Safety
    /// The caller keeps the graph alive and gives the pass exclusive access
    /// for the lifetime of this wrapper.
    pub(super) unsafe fn new(graph: *mut c_void) -> Self {
        Self(graph)
    }

    pub(super) fn nodes(&self, label: &CStr) -> impl Iterator<Item = &Node> {
        let (mut items, mut count) = (null(), 0);
        let rc = unsafe {
            cbm_gbuf_find_by_label(
                self.0,
                label.as_ptr(),
                &mut items,
                &mut count,
            )
        };
        references(rc, items, count)
    }

    pub(super) fn edges(&self, kind: &CStr) -> impl Iterator<Item = &Edge> {
        let (mut items, mut count) = (null(), 0);
        let rc = unsafe {
            cbm_gbuf_find_edges_by_type(
                self.0,
                kind.as_ptr(),
                &mut items,
                &mut count,
            )
        };
        references(rc, items, count)
    }

    pub(super) fn node(&self, id: i64) -> Option<&Node> {
        unsafe { cbm_gbuf_find_by_id(self.0, id).as_ref() }
    }

    pub(super) fn node_by_qn(&self, qn: &CStr) -> Option<&Node> {
        unsafe { cbm_gbuf_find_by_qn(self.0, qn.as_ptr()).as_ref() }
    }

    /// # Safety
    /// No CONFIGURES edge or edge index read may remain borrowed across
    /// this write. Inserting an edge does not invalidate nodes.
    pub(super) unsafe fn insert_configures(
        &self,
        source: i64,
        target: i64,
        props: &CStr,
    ) -> i64 {
        unsafe {
            cbm_gbuf_insert_edge(
                self.0,
                source,
                target,
                c"CONFIGURES".as_ptr(),
                props.as_ptr(),
            )
        }
    }
}

fn references<'a, T: 'a>(
    rc: c_int,
    items: *const *const T,
    count: c_int,
) -> impl Iterator<Item = &'a T> {
    let items = if rc == 0 && count > 0 {
        // The native index holds live pointers while the graph is borrowed.
        unsafe { slice::from_raw_parts(items, count as usize) }
    } else {
        &[]
    };
    items.iter().map(|&item| unsafe { &*item })
}

unsafe extern "C" {
    fn cbm_log(level: c_int, message: *const c_char, ...);
}

pub(super) fn log_info(message: &CStr, key: &CStr, value: &CStr) {
    const INFO: c_int = 1;
    unsafe {
        cbm_log(
            INFO,
            message.as_ptr(),
            key.as_ptr(),
            value.as_ptr(),
            null::<c_char>(),
        )
    };
}

pub(super) fn log_strategy(name: &CStr, edges: c_int) {
    const INFO: c_int = 1;
    let edges = count_string(edges);
    unsafe {
        cbm_log(
            INFO,
            c"configlinker.strategy".as_ptr(),
            c"name".as_ptr(),
            name.as_ptr(),
            c"edges".as_ptr(),
            edges.as_ptr(),
            null::<c_char>(),
        )
    };
}

pub(super) fn count_string(count: c_int) -> CString {
    CString::new(count.to_string()).expect("decimal digits have no NUL")
}
