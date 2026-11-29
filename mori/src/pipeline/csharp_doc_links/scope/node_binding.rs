//! Bind C# declarations to the graph nodes at their qualified names.

use super::{Member, NONE, Type};
use crate::ffi_output;
use crate::native_graph_buffer::{Node, cbm_gbuf_find_by_qn};
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::slice;

const QN_CAPACITY: usize = 2048;

unsafe extern "C" {
    fn cbm_label_is_type_like(label: *const c_char) -> bool;
}

// SAFETY: Names and the module string are arena-owned, NUL-terminated strings.
unsafe fn name<'a>(value: *const c_char) -> &'a [u8] {
    unsafe { CStr::from_ptr(value) }.to_bytes()
}

fn type_name(
    buf: &mut [u8; QN_CAPACITY],
    module: &[u8],
    types: &[Type],
    ty: usize,
) -> Option<usize> {
    let mut end = module.len();
    let mut current = ty as c_int;
    while current >= 0 {
        let ty = &types[current as usize];
        end += unsafe { name(ty.name) }.len() + 1;
        if end >= buf.len() {
            return None;
        }
        current = ty.outer;
    }
    let length = end;
    buf[end] = 0;
    current = ty as c_int;
    while current >= 0 {
        let ty = &types[current as usize];
        let segment = unsafe { name(ty.name) };
        let start = end - segment.len();
        buf[start..end].copy_from_slice(segment);
        buf[start - 1] = b'.';
        end = start - 1;
        current = ty.outer;
    }
    buf[..module.len()].copy_from_slice(module);
    Some(length)
}

// SAFETY: graph is the live graph buffer used during index construction.
unsafe fn find(graph: *const c_void, terminated_name: &[u8]) -> *const Node {
    let qn = CStr::from_bytes_with_nul(terminated_name)
        .expect("qualified name has exactly one NUL");
    unsafe { cbm_gbuf_find_by_qn(graph, ffi_output::c_str(qn)) }
}

fn outer_group(types: &[Type], ty: &Type) -> c_int {
    if ty.outer < 0 {
        NONE
    } else {
        types[ty.outer as usize].gid
    }
}

fn bind(
    graph: *const c_void,
    module: &[u8],
    types: &mut [Type],
    members: &mut [Member],
) -> Option<()> {
    let mut groups = HashMap::new();
    groups.try_reserve(types.len()).ok()?;
    let mut next_group = 0;
    for index in 0..types.len() {
        let ty = &types[index];
        let key = (outer_group(types, ty), unsafe { name(ty.name) });
        let (group, last) = groups.entry(key).or_insert_with(|| {
            let group = next_group;
            next_group += 1;
            (group, index)
        });
        types[index].gid = *group;
        *last = index;
    }

    let mut qn = [0; QN_CAPACITY];
    for index in 0..types.len() {
        let ty = &types[index];
        let key = (outer_group(types, ty), unsafe { name(ty.name) });
        let owns_node = groups[&key].1 == index;
        types[index].owns_node = owns_node;
        if owns_node
            && types[index].kind != b'd'
            && let Some(length) = type_name(&mut qn, module, types, index)
        {
            let node = unsafe { find(graph, &qn[..=length]) };
            if !node.is_null()
                && unsafe { cbm_label_is_type_like((*node).label) }
            {
                types[index].node = node;
            }
        }
    }
    drop(groups);

    let mut last_members = HashMap::new();
    last_members.try_reserve(members.len()).ok()?;
    for member in &*members {
        let key = (types[member.owner as usize].gid, unsafe {
            name(member.name)
        });
        last_members.insert(key, member.owner);
    }
    let mut cached_owner = NONE;
    let mut type_length = None;
    for member in members {
        let owner = member.owner as usize;
        let member_name = unsafe { name(member.name) };
        let key = (types[owner].gid, member_name);
        let last_owner = last_members[&key] as usize;
        if types[last_owner].entity != types[owner].entity
            || matches!(member.kind, b'o' | b'x')
        {
            continue;
        }
        if cached_owner != member.owner {
            cached_owner = member.owner;
            type_length = type_name(&mut qn, module, types, owner);
        }
        let Some(type_length) = type_length else {
            continue;
        };
        let length = type_length + member_name.len() + 1;
        if length >= qn.len() {
            continue;
        }
        qn[type_length] = b'.';
        qn[type_length + 1..length].copy_from_slice(member_name);
        qn[length] = 0;
        let node = unsafe { find(graph, &qn[..=length]) };
        let Some(node_ref) = (unsafe { node.as_ref() }) else {
            continue;
        };
        if node_ref.label.is_null() {
            continue;
        }
        let label = unsafe { name(node_ref.label) };
        let matches_kind = if member.kind == b'c' {
            matches!(label, b"Method" | b"Function")
        } else {
            matches!(label, b"Field" | b"Variable" | b"Property" | b"Constant")
        };
        if matches_kind {
            member.node = node;
        }
    }
    Some(())
}

#[unsafe(no_mangle)]
pub(in crate::csharp_doc_links) unsafe extern "C" fn mori_cs_doclink_bind_nodes(
    graph: *const c_void,
    module: *const c_char,
    types: *mut Type,
    type_count: c_int,
    members: *mut Member,
    member_count: c_int,
) -> bool {
    // SAFETY: Nonempty tables contain initialized declarations and are
    // writable exclusively during index construction.
    let types = if type_count == 0 {
        &mut []
    } else {
        unsafe { slice::from_raw_parts_mut(types, type_count as usize) }
    };
    let members = if member_count == 0 {
        &mut []
    } else {
        unsafe { slice::from_raw_parts_mut(members, member_count as usize) }
    };
    let bound = bind(graph, unsafe { name(module) }, types, members).is_some();
    ffi_output::rows(types);
    ffi_output::rows(members);
    bound
}
