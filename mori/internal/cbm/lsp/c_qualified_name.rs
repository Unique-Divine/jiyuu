//! Convert scoped C++ identifiers to the resolver's qualified-name format.

use std::ffi::{CStr, c_char, c_void};
use std::ptr::null;
use std::slice;

use crate::ffi_output::c_str;
use crate::go_eval::native::{Type, cbm_type_named, cbm_type_unknown};
use crate::java_type_node::cbm_arena_sprintf;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_arena_alloc, cbm_registry_lookup_type,
};
use crate::node_helpers::cbm_node_text;
use crate::ts_type_text::ffi::mark_written;

/// C lends a live qualified type node, its source and registry, and the
/// context for the namespace alias callback.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_c_parse_qualified_type(
    arena: *mut Arena,
    registry: *const TypeRegistry,
    source: *const c_char,
    node: RawNode,
    native: *mut c_void,
    namespace_alias: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
    ) -> *const c_char,
) -> Type {
    // SAFETY: The caller keeps the parser context, node, and source live.
    // The arena owns the extracted spellings and the resulting type.
    unsafe {
        let native_arena = arena.cast();
        let mut text = cbm_node_text(native_arena, node, source).cast_const();
        if text.is_null() {
            return cbm_type_unknown();
        }
        let node = BorrowedNode::from_root(&node);
        if let Some(scope) = node.field(c"scope") {
            let scope = cbm_node_text(native_arena, *scope.as_raw(), source);
            if !scope.is_null() {
                let alias = namespace_alias(native, scope);
                if !alias.is_null()
                    && let Some(name) = node.field(c"name")
                {
                    let name =
                        cbm_node_text(native_arena, *name.as_raw(), source);
                    if !name.is_null() {
                        text = cbm_arena_sprintf(
                            native_arena,
                            c_str(c"%s::%s"),
                            alias,
                            name,
                        );
                    }
                }
            }
        }

        let qualified = cbm_rust_c_build_qn(arena, text);
        // Both outcomes build the same named type. The probe accounts for lookup work.
        let _ = cbm_registry_lookup_type(registry, qualified);
        cbm_type_named(native_arena, qualified)
    }
}

/// The caller lends a NUL-terminated name and a live arena, or null for either.
/// The returned name borrows the arena or the original input on allocation failure.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_c_build_qn(
    arena: *mut Arena,
    text: *const c_char,
) -> *const c_char {
    if text.is_null() {
        return null();
    }
    // SAFETY: The caller lends the input through this function. The arena
    // allocates a disjoint buffer for the name, which cannot grow.
    unsafe {
        let bytes = CStr::from_ptr(text).to_bytes();
        let buf = cbm_arena_alloc(arena, bytes.len() + 1).cast::<u8>();
        if buf.is_null() {
            return text;
        }
        let mut i = 0;
        let mut written = 0;
        while i < bytes.len() {
            let byte = if let Some(next) = bytes[i..].strip_prefix(b"::") {
                let end =
                    next.iter().position(|&b| b == b':').unwrap_or(next.len());
                if matches!(&next[..end], b"__1" | b"__cxx11" | b"__gnu_cxx")
                    && next[end..].starts_with(b"::")
                {
                    i += end + 4;
                    continue;
                }
                i += 2;
                b'.'
            } else {
                let byte = bytes[i];
                i += 1;
                byte
            };
            buf.add(written).write(byte);
            written += 1;
        }
        buf.add(written).write(0);
        mark_written(slice::from_raw_parts(buf, written + 1));
        buf.cast()
    }
}
