//! Populate file-local Java field types from declarations in the source tree.

use std::ffi::{c_char, c_int};
use std::ptr::{copy_nonoverlapping, null};

use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::java_expression::{Action, cbm_java_eval_expression_action};
use crate::java_type_name::cbm_arena_strdup;
use crate::java_type_node::{
    JavaContext, cbm_ffi_mark_written, cbm_java_type_node_text,
};
use crate::java_walk::LocalClassWalk;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, TypeRegistry, cbm_arena_alloc};

#[repr(C)]
struct FieldSlot {
    names: *mut *const *const c_char,
    types: *mut *const Type,
}

unsafe extern "C" {
    fn cbm_java_own_field_slot(
        registry: *mut TypeRegistry,
        class: *const c_char,
    ) -> FieldSlot;
}

// The registry slot lends parallel, terminated arrays in a live arena.
unsafe fn append(
    slot: FieldSlot,
    arena: *mut Arena,
    name: *const c_char,
    ty: Type,
) {
    if slot.names.is_null() {
        return;
    }
    // SAFETY: The slot points into the own registry. The new allocations
    // do not move its row or overlap the old field arrays.
    unsafe {
        let old_names = *slot.names;
        let old_types = *slot.types;
        let mut count = 0;
        while !old_names.is_null() && !(*old_names.add(count)).is_null() {
            count += 1;
        }
        if count != 0 && old_types.is_null() {
            return;
        }
        let name_bytes = (count + 2) * size_of::<*const c_char>();
        let type_bytes = (count + 2) * size_of::<Type>();
        let names = cbm_arena_alloc(arena, name_bytes).cast::<*const c_char>();
        let types = cbm_arena_alloc(arena, type_bytes).cast::<Type>();
        if names.is_null() || types.is_null() {
            return;
        }
        if count != 0 {
            copy_nonoverlapping(old_names, names, count);
            copy_nonoverlapping(old_types, types, count);
        }
        names.add(count).write(cbm_arena_strdup(arena, name));
        types.add(count).write(if ty.is_null() {
            cbm_type_unknown()
        } else {
            ty
        });
        names.add(count + 1).write(null());
        types.add(count + 1).write(null());
        cbm_ffi_mark_written(names.cast(), name_bytes);
        cbm_ffi_mark_written(types.cast(), type_bytes);
        *slot.names = names;
        *slot.types = types;
    }
}

/// # Safety
///
/// C lends a live context, registry, arena, and enclosing-class slot. The
/// non-null node belongs to the tree parsed from this context's source.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_java_populate_fields(
    ctx: *mut JavaContext,
    registry: *mut TypeRegistry,
    arena: *mut Arena,
    enclosing_class: *mut *const c_char,
    module: *const c_char,
    node: &RawNode,
) {
    let walk = LocalClassWalk {
        ctx,
        arena,
        enclosing_class,
        module,
    };
    // SAFETY: The traversal preserves the live class context. The registry
    // keeps own field slots valid while arena arrays are appended.
    unsafe {
        walk.visit(
            BorrowedNode::from_root(node),
            null(),
            &mut |member, kind, class| {
                if kind != c"field_declaration" {
                    return;
                }
                let ty = member.field(c"type").map_or_else(
                    || cbm_type_unknown(),
                    |ty| {
                        cbm_java_eval_expression_action(
                            ctx,
                            ty.as_raw(),
                            Action::ParseType as c_int,
                        )
                    },
                );
                for declarator in member.named_children() {
                    if declarator.kind() != c"variable_declarator" {
                        continue;
                    }
                    let Some(name) = declarator.field(c"name") else {
                        continue;
                    };
                    let name = cbm_java_type_node_text(ctx, name.as_raw());
                    if !name.is_null() {
                        append(
                            cbm_java_own_field_slot(registry, class),
                            arena,
                            name,
                            ty,
                        );
                    }
                }
            },
        );
    }
}
