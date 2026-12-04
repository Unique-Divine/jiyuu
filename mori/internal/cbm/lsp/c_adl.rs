//! Argument-dependent function lookup for C++.

use std::ffi::{CStr, c_char, c_void};
use std::ptr::null;

use crate::c_name_lookup::qualified_name;
use crate::ffi_output::{c_str, written};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_arena_sprintf, cbm_arena_strndup,
    cbm_registry_lookup_symbol,
};

const MAX_NAMESPACES: usize = 8;
const MAX_INDEXED_ARGUMENTS: u32 = 8;

/// The caller lends a null or NUL-terminated type name and its arena.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_adl_namespace(
    arena: *mut Arena,
    qn: *const c_char,
) -> *const c_char {
    if qn.is_null() {
        return null();
    }
    // SAFETY: The type name stays live for the scan and arena copy.
    unsafe {
        let bytes = CStr::from_ptr(qn).to_bytes();
        match bytes.iter().rposition(|&byte| byte == b'.') {
            Some(dot) if dot > 0 => cbm_arena_strndup(arena, qn, dot),
            _ => null(),
        }
    }
}

#[repr(C)]
struct AdlLookup {
    context: *mut c_void,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    module_qn: *const c_char,
    argument_qn:
        unsafe extern "C" fn(*mut c_void, *const RawNode) -> *const c_char,
}

/// C lends a live call node and context. The callback evaluates one
/// argument and returns its simplified type name, if any.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_adl_resolve(
    lookup: &AdlLookup,
    name: *const c_char,
    call: RawNode,
) -> *const c_char {
    if name.is_null() || call.is_null() {
        return null();
    }
    // SAFETY: The tree and the arena outlive the lookup. The borrowed view is
    // separate from the resolver context that the callback can mutate.
    unsafe {
        let call = BorrowedNode::from_root(&call);
        let Some(arguments) = call.field(c"arguments") else {
            return null();
        };
        let mut namespaces = [null(); MAX_NAMESPACES];
        let mut count = 0;
        let argument_count = arguments.named_child_count();
        let short = argument_count <= MAX_INDEXED_ARGUMENTS;
        let indexed = (0..if short { argument_count } else { 0 })
            .filter_map(|index| arguments.named_child(index));
        // Indexed lookup starts at the first child each time. Keep the
        // linear cursor walk for wide lists, even if few arguments add a namespace.
        let wide = (!short).then(|| arguments.named_children());
        for argument in indexed.chain(wide.into_iter().flatten()) {
            written(argument.as_raw(), 1);
            let qn = (lookup.argument_qn)(lookup.context, argument.as_raw());
            let namespace = cbm_rust_c_adl_namespace(lookup.arena, qn);
            if namespace.is_null() {
                continue;
            }
            let spelling = CStr::from_ptr(namespace);
            if namespaces[..count]
                .iter()
                .any(|&known| CStr::from_ptr(known) == spelling)
            {
                continue;
            }
            namespaces[count] = namespace;
            count += 1;
            if count == MAX_NAMESPACES {
                break;
            }
        }

        for &namespace in &namespaces[..count] {
            let mut row =
                cbm_registry_lookup_symbol(lookup.registry, namespace, name);
            if row.is_null() && !lookup.module_qn.is_null() {
                let prefixed = cbm_arena_sprintf(
                    lookup.arena,
                    c_str(c"%s.%s"),
                    lookup.module_qn,
                    namespace,
                );
                row =
                    cbm_registry_lookup_symbol(lookup.registry, prefixed, name);
            }
            if !row.is_null() {
                return qualified_name(row);
            }
        }
        null()
    }
}
