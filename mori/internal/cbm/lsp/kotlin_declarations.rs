//! Register Kotlin top-level declarations in source order.

use std::ffi::c_char;
use std::ptr;

use crate::go_eval::native::TYPE_NAMED;
use crate::kotlin_ast_signature::{child_kind, type_kind};
use crate::kotlin_member_lookup::kt_join_dot;
use crate::kotlin_type_declaration::cbm_kotlin_type_declaration_qn;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_parse_type_node, cbm_kotlin_type_node_text,
};
use crate::native_hash_table::{HashTable, cbm_ht_set};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::Arena;

#[repr(C)]
pub(crate) enum Declaration {
    Class,
    Object,
    Function,
    Property,
}

unsafe extern "C" {
    fn cbm_kotlin_register_top_level_declaration(
        ctx: *mut KotlinContext,
        node: &RawNode,
        kind: Declaration,
    );
    fn cbm_kotlin_register_top_level_alias(
        ctx: *mut KotlinContext,
        qualified_name: *const c_char,
        short_name: *const c_char,
        alias_of: *const c_char,
    );
}

pub(crate) fn name_child(node: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    [c"simple_identifier", c"type_identifier", c"identifier"]
        .into_iter()
        .find_map(|kind| {
            node.indexed_children().find(|child| child.kind() == kind)
        })
}

// The context and arena are live. The alias belongs to the context's tree.
unsafe fn register_alias(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    package: *const c_char,
    alias: BorrowedNode<'_>,
) {
    let name = alias.field(c"name").or_else(|| name_child(alias));
    let Some(name) = name else {
        return;
    };
    // SAFETY: The name and its return value borrow the declaration's context.
    unsafe {
        let short_name = cbm_kotlin_type_node_text(ctx, name.as_raw());
        if short_name.is_null() {
            return;
        }
        let qualified_name = kt_join_dot(arena.cast(), package, short_name);
        let rhs = alias.field(c"type").or_else(|| {
            let name_end = name.range().end;
            alias
                .named_children()
                .skip_while(|child| child.range().start < name_end)
                .find(|&child| {
                    type_kind(child) || child.kind() == c"function_type"
                })
        });
        let underlying = rhs.map_or(ptr::null(), |node| {
            cbm_kotlin_parse_type_node(ctx, arena, node.as_raw())
        });
        let alias_of =
            if !underlying.is_null() && (*underlying).kind == TYPE_NAMED {
                (*underlying).data.name
            } else {
                ptr::null()
            };
        cbm_kotlin_register_top_level_alias(
            ctx,
            qualified_name,
            short_name,
            alias_of,
        );
    }
}

/// Add the classes inside the classes of `parent` to the table, by QN.
///
/// # Safety
/// The context, arena, table and tree are live, and the prefix is a C string.
pub(crate) unsafe fn collect_nested_types(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    nested: *mut HashTable,
    prefix: *const c_char,
    parent: BorrowedNode<'_>,
    inside: bool,
) {
    for child in parent.named_children() {
        let companion = child.kind() == c"companion_object";
        // SAFETY: The names go into the arena, which outlives the table.
        unsafe {
            match child.kind().to_bytes() {
                b"class_declaration"
                | b"object_declaration"
                | b"companion_object" => {
                    let mut class = ptr::null();
                    cbm_kotlin_type_declaration_qn(
                        ctx,
                        arena,
                        child.as_raw(),
                        prefix,
                        companion,
                        &mut class,
                    );
                    if class.is_null() {
                        continue;
                    }
                    if inside {
                        cbm_ht_set(nested, class, class.cast_mut().cast());
                    }
                    if let Some(body) = child_kind(child, c"class_body")
                        .or_else(|| child_kind(child, c"enum_class_body"))
                    {
                        collect_nested_types(
                            ctx, arena, nested, class, body, true,
                        );
                    }
                }
                b"ERROR" => collect_nested_types(
                    ctx, arena, nested, prefix, child, inside,
                ),
                _ => {}
            }
        }
    }
}

// The caller keeps the context, arena, package string, and tree live.
unsafe fn collect(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    package: *const c_char,
    parent: BorrowedNode<'_>,
) {
    for child in parent.named_children() {
        let kind = match child.kind().to_bytes() {
            b"class_declaration" => Declaration::Class,
            b"object_declaration" => Declaration::Object,
            b"function_declaration" => Declaration::Function,
            b"property_declaration" => Declaration::Property,
            b"type_alias" => {
                // SAFETY: The alias borrows the live source tree.
                unsafe { register_alias(ctx, arena, package, child) };
                continue;
            }
            b"ERROR" => {
                // The parser can recover declarations inside an error node.
                // SAFETY: The child borrows the same live source tree.
                unsafe { collect(ctx, arena, package, child) };
                continue;
            }
            _ => continue,
        };
        // SAFETY: The declaration belongs to the live context's tree.
        unsafe {
            cbm_kotlin_register_top_level_declaration(ctx, child.as_raw(), kind)
        };
    }
}

/// # Safety
///
/// The caller lends a live Kotlin context and its arena. A non-null package
/// is a C string, and a non-null root belongs to the context's source tree.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_collect_top_level_decls(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    package: *const c_char,
    root: &RawNode,
) {
    if !root.is_null() {
        // SAFETY: The caller keeps the input tree and context alive.
        unsafe { collect(ctx, arena, package, BorrowedNode::from_root(root)) };
    }
}
