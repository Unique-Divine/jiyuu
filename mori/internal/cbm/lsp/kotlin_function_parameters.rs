//! Bind Kotlin function parameters in the current lexical scope.

use std::ffi::{c_char, c_void};

use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_declarations::name_child;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_parse_type_node, cbm_kotlin_type_node_text,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_strdup};

unsafe extern "C" {
    fn cbm_scope_bind(scope: *mut c_void, name: *const c_char, ty: Type);
}

/// # Safety
/// The caller keeps the context, scope, and tree parsed from the context's
/// source live for the call. The arena and any bound receiver type must live
/// as long as the scope uses the resulting bindings.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_bind_function_parameters(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    scope: *mut c_void,
    this_type: Type,
    function: &RawNode,
) {
    if function.is_null() {
        return;
    }
    // SAFETY: The declaration borrows the caller's live tree.
    let function = unsafe { BorrowedNode::from_root(function) };
    let Some(parameters) = function
        .field(c"parameters")
        .or_else(|| child_kind(function, c"function_value_parameters"))
        .or_else(|| {
            // An `init` block sees the parameters of the primary constructor.
            let initializer = function.kind() == c"anonymous_initializer";
            let class = initializer.then(|| function.parent()?.parent())??;
            child_kind(class, c"primary_constructor")
        })
    else {
        return;
    };
    for parameter in parameters
        .indexed_children()
        .filter(|child| child.is_named())
    {
        if !matches!(
            parameter.kind().to_bytes(),
            b"parameter" | b"_lambda_parameter" | b"class_parameter"
        ) {
            continue;
        }
        let Some(name) =
            parameter.field(c"name").or_else(|| name_child(parameter))
        else {
            continue;
        };
        // SAFETY: The name and type nodes come from the context's tree. The
        // scope and stored names and types use the caller's arena.
        unsafe {
            let name = cbm_kotlin_type_node_text(ctx, name.as_raw());
            if name.is_null() {
                continue;
            }
            let type_node = parameter.field(c"type").or_else(|| {
                [c"type", c"user_type", c"nullable_type"]
                    .into_iter()
                    .find_map(|kind| child_kind(parameter, kind))
            });
            let ty = type_node.map_or_else(
                || cbm_type_unknown(),
                |node| cbm_kotlin_parse_type_node(ctx, arena, node.as_raw()),
            );
            cbm_scope_bind(scope, cbm_arena_strdup(arena, name), ty);
        }
    }
    if !this_type.is_null() {
        // SAFETY: The receiver type stays live with the caller's scope.
        unsafe { cbm_scope_bind(scope, c"this".as_ptr(), this_type) };
    }
}
