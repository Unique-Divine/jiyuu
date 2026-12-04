//! Bind C# declarations to graph nodes in source-path order.

use super::super::scope::{files::File, node_binding::bind_nodes};
use std::ffi::{c_int, c_void};

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_bind_file_nodes(
    graph: *const c_void,
    files: *mut File,
    count: c_int,
    oom: *mut bool,
) -> bool {
    // The doclinks caller sorts the inputs, and the file builder keeps that order.
    for index in 0..count as usize {
        // SAFETY: The builder supplies count initialized rows and an exclusive OOM flag.
        let file = unsafe { &mut *files.add(index) };
        let ok = unsafe {
            bind_nodes(
                graph,
                file.module,
                file.types,
                file.type_count,
                file.members,
                file.member_count,
            )
        };
        if !ok {
            unsafe { *oom = true };
            return false;
        }
    }
    true
}
