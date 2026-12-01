//! Type Java identifiers and field accesses using the resolver's native scope.

use std::ffi::{CStr, c_char, c_int, c_void};

use crate::go_eval::native::{
    Type, cbm_type_builtin, cbm_type_named, cbm_type_unknown,
};
use crate::java_expression::{Action, cbm_java_eval_expression_action};
use crate::java_type_name::cbm_java_type_import_row;
use crate::java_type_node::{
    JavaContext, cbm_java_type_node_text, java_resolve_type_name,
};
use crate::native_scope::cbm_scope_lookup;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::cbm_arena_strndup;

pub(crate) const STATIC_IMPORT: c_int = 1;

#[repr(C)]
pub(crate) struct LookupView {
    pub(crate) arena: *mut c_void,
    pub(crate) scope: *const c_void,
    pub(crate) class_qn: *const c_char,
    enclosing_classes: *const *const c_char,
    enclosing_depth: c_int,
    pub(crate) import_names: *const *const c_char,
    pub(crate) import_targets: *const *const c_char,
    pub(crate) import_kinds: *const c_int,
}

#[repr(C)]
struct FieldReceiver {
    owner: *const c_char,
    is_array: bool,
}

unsafe extern "C" {
    pub(crate) fn cbm_type_is_unknown(ty: Type) -> bool;
    fn java_lookup_field_type(
        ctx: *mut JavaContext,
        class_qn: *const c_char,
        name: *const c_char,
    ) -> Type;
    fn cbm_java_field_receiver(ty: Type) -> FieldReceiver;
}

unsafe fn known(ty: Type) -> Option<Type> {
    // SAFETY: A non-null type comes from the native evaluator or registry.
    (!unsafe { cbm_type_is_unknown(ty) }).then_some(ty)
}

/// # Safety
///
/// C lends a live context, a non-null name, and the view into the context.
/// Registry and scope types survive until the caller finishes evaluation.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_java_resolve_identifier(
    ctx: *mut JavaContext,
    name: *const c_char,
    view: &LookupView,
) -> Type {
    // SAFETY: The scope, enclosing classes, import rows, and arena belong to
    // the same context. Import iteration updates its index without moving rows.
    unsafe {
        if let Some(ty) = known(cbm_scope_lookup(view.scope.cast(), name)) {
            return ty;
        }
        if let Some(ty) = known(java_lookup_field_type(ctx, view.class_qn, name))
        {
            return ty;
        }
        for index in (0..view.enclosing_depth.saturating_sub(1)).rev() {
            let outer = *view.enclosing_classes.add(index as usize);
            if let Some(ty) = known(java_lookup_field_type(ctx, outer, name)) {
                return ty;
            }
        }

        let spelling = CStr::from_ptr(name);
        let mut row = cbm_java_type_import_row(ctx, name, -1);
        while row >= 0 {
            let index = row as usize;
            if *view.import_kinds.add(index) == STATIC_IMPORT
                && CStr::from_ptr(*view.import_names.add(index)) == spelling
            {
                let target = *view.import_targets.add(index);
                if !target.is_null()
                    && let Some(dot) = CStr::from_ptr(target)
                        .to_bytes()
                        .iter()
                        .rposition(|&b| b == b'.')
                {
                    let owner =
                        cbm_arena_strndup(view.arena.cast(), target, dot);
                    if let Some(ty) =
                        known(java_lookup_field_type(ctx, owner, name))
                    {
                        return ty;
                    }
                }
                return cbm_type_unknown();
            }
            row = cbm_java_type_import_row(ctx, name, row);
        }

        let qn = java_resolve_type_name(ctx, name);
        if qn.is_null() {
            cbm_type_unknown()
        } else {
            cbm_type_named(view.arena, qn)
        }
    }
}

/// # Safety
///
/// C lends the context, its arena and scope, and a node in its live tree.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_java_eval_field_access(
    ctx: *mut JavaContext,
    arena: *mut c_void,
    scope: *const c_void,
    node: &RawNode,
) -> Type {
    // SAFETY: Borrowed nodes are part of the same tree. Native routines return
    // types and text owned by the arena, registry, or unknown singleton.
    unsafe {
        let node = BorrowedNode::from_root(node);
        let Some(field) = node.field(c"field") else {
            return cbm_type_unknown();
        };
        let name = cbm_java_type_node_text(ctx, field.as_raw());
        if name.is_null() {
            return cbm_type_unknown();
        }
        let spelling = CStr::from_ptr(name);
        let object = node.field(c"object");
        if let Some(object) = object.filter(|node| node.kind() == c"identifier")
        {
            let text = cbm_java_type_node_text(ctx, object.as_raw());
            if !text.is_null() && CStr::from_ptr(text) == c"System" {
                match spelling.to_bytes() {
                    b"out" | b"err" => {
                        return cbm_type_named(
                            arena,
                            c"java.io.PrintStream".as_ptr(),
                        );
                    }
                    b"in" => {
                        return cbm_type_named(
                            arena,
                            c"java.io.InputStream".as_ptr(),
                        );
                    }
                    _ => {}
                }
            }
        }

        let ty = object.map_or_else(
            || cbm_type_unknown(),
            |node| {
                cbm_java_eval_expression_action(
                    ctx,
                    node.as_raw(),
                    Action::Evaluate as c_int,
                )
            },
        );
        let receiver = cbm_java_field_receiver(ty);
        if receiver.is_array && spelling == c"length" {
            return cbm_type_builtin(arena, c"int".as_ptr());
        }
        if object.is_some_and(|node| node.kind() == c"this")
            && let Some(ty) = known(cbm_scope_lookup(scope.cast(), name))
        {
            return ty;
        }
        if let Some(ty) =
            known(java_lookup_field_type(ctx, receiver.owner, name))
        {
            return ty;
        }
        if object.is_some()
            && let Some(ty) = known(cbm_scope_lookup(scope.cast(), name))
        {
            return ty;
        }
        cbm_type_unknown()
    }
}
