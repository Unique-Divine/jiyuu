//! `ui/layout3d.h` for the C callers: Atlas pages and the native UI tests.

use std::borrow::Cow;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;

use crate::ffi_output;
use crate::ui_layout::{self as layout, Edge, Layout, Node, connection};
use crate::ui_layout_regions as regions;

const CBM_MEM_CLASS_OTHER: c_int = 0;

unsafe extern "C" {
    fn cbm_alloc(class: c_int, bytes: usize) -> *mut c_void;
    fn cbm_free(class: c_int, block: *mut c_void);
}

/// `cbm_layout_node_t`.
#[repr(C)]
struct NodeAbi {
    id: i64,
    x: f32,
    y: f32,
    z: f32,
    label: *const c_char,
    name: *const c_char,
    qualified_name: *const c_char,
    file_path: *const c_char,
    start_line: c_int,
    end_line: c_int,
    size: f32,
    color: u32,
    in_calls: c_int,
    out_calls: c_int,
    status: *const c_char,
}

/// `cbm_layout_edge_t`.
#[repr(C)]
struct EdgeAbi {
    source: i64,
    target: i64,
    kind: *const c_char,
}

/// `cbm_layout_result_t`.
#[repr(C)]
pub struct ResultAbi {
    nodes: *const NodeAbi,
    node_count: c_int,
    edges: *const EdgeAbi,
    edge_count: c_int,
    total_nodes: c_int,
}

/// The rows behind a result handed to C. `abi` comes first so the result
/// pointer is also this allocation's pointer.
#[repr(C)]
struct OwnedResult {
    abi: ResultAbi,
    nodes: Vec<NodeAbi>,
    edges: Vec<EdgeAbi>,
    layout: Layout,
}

fn lend(value: Option<&CStr>) -> *const c_char {
    value.map_or(ptr::null(), ffi_output::c_str)
}

fn into_c(layout: Layout) -> *mut ResultAbi {
    let nodes: Vec<NodeAbi> = layout
        .nodes
        .iter()
        .map(|node| NodeAbi {
            id: node.id,
            x: node.at[0],
            y: node.at[1],
            z: node.at[2],
            label: lend(node.label.as_deref()),
            name: lend(node.name.as_deref()),
            qualified_name: lend(node.qualified_name.as_deref()),
            file_path: lend(node.file_path.as_deref()),
            start_line: node.start_line,
            end_line: node.end_line,
            size: node.size,
            color: node.color,
            in_calls: node.in_calls,
            out_calls: node.out_calls,
            status: lend(node.status.as_deref()),
        })
        .collect();
    let edges: Vec<EdgeAbi> = layout
        .edges
        .iter()
        .map(|edge| EdgeAbi {
            source: edge.source,
            target: edge.target,
            kind: lend(edge.kind.as_deref()),
        })
        .collect();
    ffi_output::rows(&nodes);
    ffi_output::rows(&edges);
    let owned = Box::new(OwnedResult {
        abi: ResultAbi {
            nodes: nodes.as_ptr(),
            node_count: nodes.len() as c_int,
            edges: edges.as_ptr(),
            edge_count: edges.len() as c_int,
            total_nodes: layout.total_nodes,
        },
        nodes,
        edges,
        layout,
    });
    ffi_output::rows(std::slice::from_ref(&owned.abi));
    Box::into_raw(owned).cast()
}

/// A NUL-terminated copy in `CBM_MEM_CLASS_OTHER`, which C releases.
fn c_string(bytes: &[u8]) -> *mut c_char {
    // SAFETY: the block holds the bytes and a terminator.
    unsafe {
        let block = cbm_alloc(CBM_MEM_CLASS_OTHER, bytes.len() + 1).cast::<u8>();
        if !block.is_null() {
            block.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
            block.add(bytes.len()).write(0);
            ffi_output::written(block, bytes.len() + 1);
        }
        block.cast()
    }
}

/// # Safety
///
/// `text` must be null or a NUL-terminated string that outlives the result.
unsafe fn borrow<'a>(text: *const c_char) -> Option<&'a CStr> {
    // SAFETY: the caller supplies the string.
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) })
}

// SAFETY for the exported calls: `store` is null or an open store that this
// thread may read, strings are null or NUL-terminated, and all of them stay
// live for the call. Results are released once, with the function layout3d.h
// names.

/// `level`, `center_node` and `radius` have never changed the result.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_layout_compute(
    store: *mut c_void,
    project: *const c_char,
    _level: c_int,
    _center_node: *const c_char,
    _radius: c_int,
    max_nodes: c_int,
) -> *mut ResultAbi {
    let (Some(db), Some(project)) =
        (unsafe { connection(store) }, unsafe { borrow(project) })
    else {
        return ptr::null_mut();
    };
    into_c(layout::compute(&db, project, max_nodes))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_layout_compute_region(
    store: *mut c_void,
    project: *const c_char,
    region_id: c_int,
    max_nodes: c_int,
) -> *mut ResultAbi {
    let (Some(db), Some(project), Ok(region)) = (
        unsafe { connection(store) },
        unsafe { borrow(project) },
        usize::try_from(region_id),
    ) else {
        return ptr::null_mut();
    };
    regions::compute_region(&db, project, region, max_nodes)
        .map_or(ptr::null_mut(), into_c)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_layout_free(result: *mut ResultAbi) {
    if !result.is_null() {
        // SAFETY: into_c made this pointer from a boxed OwnedResult.
        drop(unsafe { Box::from_raw(result.cast::<OwnedResult>()) });
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_layout_to_json(
    result: *const ResultAbi,
) -> *mut c_char {
    /// # Safety
    ///
    /// `rows` must point to `count` live rows, or `count` must be 0.
    unsafe fn slice<'a, T>(rows: *const T, count: c_int) -> &'a [T] {
        if count <= 0 {
            return &[];
        }
        // SAFETY: the caller supplies the rows.
        unsafe { std::slice::from_raw_parts(rows, count as usize) }
    }
    // SAFETY: C lends a complete result for this call.
    let Some(result) = (unsafe { result.as_ref() }) else {
        return ptr::null_mut();
    };
    let owned = |text| unsafe { borrow(text) }.map(CStr::to_owned);
    let layout = Layout {
        nodes: unsafe { slice(result.nodes, result.node_count) }
            .iter()
            .map(|node| Node {
                id: node.id,
                at: [node.x, node.y, node.z],
                label: owned(node.label),
                name: owned(node.name),
                qualified_name: owned(node.qualified_name),
                file_path: owned(node.file_path),
                start_line: node.start_line,
                end_line: node.end_line,
                size: node.size,
                color: node.color,
                in_calls: node.in_calls,
                out_calls: node.out_calls,
                status: owned(node.status).map(Cow::Owned),
            })
            .collect(),
        edges: unsafe { slice(result.edges, result.edge_count) }
            .iter()
            .map(|edge| Edge {
                source: edge.source,
                target: edge.target,
                kind: owned(edge.kind).map(CString::into),
            })
            .collect(),
        total_nodes: result.total_nodes,
    };
    c_string(&layout.json())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_layout_free_json(json: *mut c_char) {
    // SAFETY: cbm_layout_to_json allocated the string in this class.
    unsafe { cbm_free(CBM_MEM_CLASS_OTHER, json.cast()) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_layout_regions_json(
    store: *mut c_void,
    project: *const c_char,
) -> *mut c_char {
    let (Some(db), Some(project)) =
        (unsafe { connection(store) }, unsafe { borrow(project) })
    else {
        return ptr::null_mut();
    };
    regions::json(&db, project).map_or(ptr::null_mut(), |json| c_string(&json))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_layout_region_for_file(
    store: *mut c_void,
    project: *const c_char,
    file_path: *const c_char,
    name_out: *mut *mut c_char,
) -> c_int {
    // SAFETY: C passes null or a writable pointer.
    if !name_out.is_null() {
        unsafe { ffi_output::write(name_out, ptr::null_mut()) };
    }
    let (Some(db), Some(project), Some(path)) = (
        unsafe { connection(store) },
        unsafe { borrow(project) },
        unsafe { borrow(file_path) }.filter(|path| !path.is_empty()),
    ) else {
        return -1;
    };
    let Some((region, name)) = regions::region_for_file(&db, project, path)
    else {
        return -1;
    };
    if !name_out.is_null() {
        unsafe { ffi_output::write(name_out, c_string(name.to_bytes())) };
    }
    region as c_int
}

#[unsafe(no_mangle)]
extern "C" fn cbm_layout_regions_cache_clear() {
    regions::clear_cache();
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "ui_test.rs"]
mod ui;
