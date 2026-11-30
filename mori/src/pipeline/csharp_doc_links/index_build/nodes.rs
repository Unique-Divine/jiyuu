//! Bind C# declarations to graph nodes in source-path order.

use super::super::scope::{
    files::File, node_binding::mori_cs_doclink_bind_nodes,
};
use std::ffi::{CStr, c_int, c_void};
use std::slice;

const MEMORY_OTHER: c_int = 0;

unsafe extern "C" {
    fn cbm_alloc(class: c_int, bytes: usize) -> *mut c_void;
    fn cbm_free(class: c_int, allocation: *mut c_void);
}

struct FileOrder<'a> {
    path: &'a CStr,
    index: c_int,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_bind_file_nodes(
    graph: *const c_void,
    files: *mut File,
    count: c_int,
    oom: *mut bool,
    work: unsafe extern "C" fn(u64),
) -> bool {
    let count = count as usize;
    let order = unsafe {
        cbm_alloc(MEMORY_OTHER, count.max(1) * size_of::<FileOrder<'_>>())
    }
    .cast::<FileOrder<'_>>();
    if order.is_null() {
        unsafe { *oom = true };
        return false;
    }

    // SAFETY: The builder owns the initialized rows and the temporary sort array.
    for index in 0..count {
        let path = unsafe { (*files.add(index)).path };
        let path = if path.is_null() {
            c""
        } else {
            unsafe { CStr::from_ptr(path) }
        };
        unsafe {
            order.add(index).write(FileOrder {
                path,
                index: index as c_int,
            })
        };
    }
    let sorted = unsafe { slice::from_raw_parts_mut(order, count) };
    sorted.sort_unstable_by(|left, right| {
        left.path
            .cmp(right.path)
            .then_with(|| left.index.cmp(&right.index))
    });
    let ok = sorted.iter().all(|row| unsafe {
        let file = &mut *files.add(row.index as usize);
        work(2 * (file.type_count as u64 + file.member_count as u64));
        mori_cs_doclink_bind_nodes(
            graph,
            file.module,
            file.types,
            file.type_count,
            file.members,
            file.member_count,
        )
    });
    unsafe {
        *oom |= !ok;
        cbm_free(MEMORY_OTHER, order.cast());
    }
    ok
}
