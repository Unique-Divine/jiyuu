//! Prepare a Kotlin file for resolution and walk its declarations.

use std::ffi::{c_char, c_int};

use crate::kotlin_declarations::{
    cbm_kotlin_collect_top_level_decls, collect_nested_types,
};
use crate::kotlin_import_binding::{
    cbm_kotlin_parse_import_directive, cbm_kotlin_parse_package_header,
};
use crate::kotlin_type_node::KotlinContext;
use crate::native_hash_table::{HashTable, cbm_ht_create, cbm_ht_free};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_registry_finalize_into,
};

unsafe extern "C" {
    fn cbm_kotlin_visit_top_level(
        ctx: *mut KotlinContext,
        root: &RawNode,
        owner: *const c_char,
    );
}

/// # Safety
/// The caller lends the live context, arena, its package slot and registry,
/// and a root node from the supplied source. A non-null overlay arena remains
/// live as long as the registry's indexes. The slot for nested types belongs to
/// the context and is null again on return.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_process_file(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    package: *mut *const c_char,
    source: *const u8,
    source_len: c_int,
    registry: *mut TypeRegistry,
    overlay_arena: *mut Arena,
    nested_types: *mut *const HashTable,
    root: &RawNode,
) {
    // SAFETY: The source, tree, context slots, and registry are live.
    unsafe {
        let len = source_len.max(0) as usize;
        for child in BorrowedNode::from_root(root).named_children() {
            match child.kind().to_bytes() {
                b"package_header" => {
                    let name = cbm_kotlin_parse_package_header(
                        arena.cast(),
                        source,
                        len,
                        child.as_raw(),
                    );
                    if !name.is_null() && *name != 0 {
                        *package = name;
                    }
                }
                b"import_list" => {
                    for import in child.named_children() {
                        cbm_kotlin_parse_import_directive(
                            ctx.cast(),
                            source,
                            len,
                            import.as_raw(),
                        );
                    }
                }
                b"import" | b"import_directive" | b"import_header" => {
                    cbm_kotlin_parse_import_directive(
                        ctx.cast(),
                        source,
                        len,
                        child.as_raw(),
                    );
                }
                _ => {}
            }
        }

        let nested = cbm_ht_create(16);
        if !nested.is_null() {
            let root = BorrowedNode::from_root(root);
            collect_nested_types(ctx, arena, nested, *package, root, false);
            *nested_types = nested;
        }
        cbm_kotlin_collect_top_level_decls(ctx, arena, *package, root);
        if !overlay_arena.is_null() && !registry.is_null() {
            // Index own-file rows after collecting declarations and before resolving calls.
            cbm_registry_finalize_into(registry, overlay_arena);
        }
        cbm_kotlin_visit_top_level(ctx, root, std::ptr::null());
        *nested_types = std::ptr::null();
        cbm_ht_free(nested);
    }
}
