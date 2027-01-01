//! Prepare and restore Kotlin function scopes while resolving their bodies.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use crate::go_eval::native::{Type, cbm_type_named};
use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_class_registration::inherited_fields_name;
use crate::kotlin_function_parameters::cbm_kotlin_bind_function_parameters;
use crate::kotlin_member_lookup::{
    TypeMembers, cbm_kotlin_type_members, unaliased,
};
use crate::kotlin_type_node::{KotlinContext, cbm_kotlin_eval_expression_type};
use crate::native_scope::cbm_scope_lookup_local;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_arena_strdup, cbm_registry_lookup_type,
};

pub(crate) const PARENT_DEPTH: u32 = 8;

#[repr(C)]
struct FunctionBodyView {
    arena: *mut Arena,
    registry: *const TypeRegistry,
    scope: *mut *mut c_void,
    function: *mut *const c_char,
    class: *mut *const c_char,
    this_type: *mut Type,
    super_type: *mut Type,
    super_name: *mut *const c_char,
}

unsafe extern "C" {
    fn cbm_scope_push(arena: *mut Arena, parent: *mut c_void) -> *mut c_void;
    fn cbm_scope_pop(scope: *mut c_void) -> *mut c_void;
    fn cbm_scope_bind(scope: *mut c_void, name: *const c_char, ty: Type);
    fn cbm_kotlin_copy_method_field_delegate(
        ctx: *mut KotlinContext,
        owner: *const c_char,
        name: *const c_char,
    );
    fn cbm_kotlin_visit_block_statements(
        ctx: *mut KotlinContext,
        block: &RawNode,
    );
    fn cbm_kotlin_resolve_call_child(ctx: *mut KotlinContext, child: &RawNode);
}

fn body_node(function: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    function
        .field(c"body")
        .or_else(|| {
            function
                .indexed_children()
                .find(|child| child.kind() == c"function_body")
        })
        .or_else(|| {
            function
                .indexed_children()
                .find(|child| child.kind() == c"block")
        })
        .or_else(|| {
            // Some grammar variants place a bare expression under the declaration.
            function
                .named_children()
                .filter(|child| {
                    !matches!(
                        child.kind().to_bytes(),
                        b"modifiers"
                            | b"identifier"
                            | b"simple_identifier"
                            | b"function_value_parameters"
                            | b"type_parameters"
                            | b"type_constraints"
                            | b"annotation"
                            | b"constructor_delegation_call"
                    )
                })
                .last()
        })
}

/// Binds the properties of a class and its parents in one scope.
pub(crate) struct PropertyBinder {
    pub(crate) ctx: *mut KotlinContext,
    pub(crate) arena: *mut Arena,
    pub(crate) registry: *const TypeRegistry,
    pub(crate) scope: *mut c_void,
}

impl PropertyBinder {
    /// Bind the properties of a class, then those of its parents. A name that the
    /// scope already has wins: a parameter, or the property of a nearer class.
    ///
    /// # Safety
    /// The context, the scope, and the registry rows are live.
    unsafe fn class(
        &self,
        owner: *const c_char,
        members: TypeMembers,
        parents: u32,
    ) {
        // SAFETY: Names and types are null-terminated arrays of the registry row.
        unsafe {
            let mut names = members.field_names;
            let mut types = members.field_types;
            while !names.is_null() && !types.is_null() && !(*names).is_null() {
                let name = *names;
                if cbm_scope_lookup_local(self.scope.cast(), name).is_null() {
                    cbm_scope_bind(
                        self.scope,
                        cbm_arena_strdup(self.arena, name),
                        *types,
                    );
                    cbm_kotlin_copy_method_field_delegate(self.ctx, owner, name);
                }
                names = names.add(1);
                types = types.add(1);
            }
            if parents > 0 {
                self.parents(members.embedded_types, parents - 1);
            }
        }
    }

    /// Bind what a class sees of its parents, a null-terminated list or null.
    /// Only parents in the same file count, because others do not say what is private.
    ///
    /// # Safety
    /// The context, the scope, the list, and the registry rows are live.
    pub(crate) unsafe fn parents(
        &self,
        mut parent: *const *const c_char,
        depth: u32,
    ) {
        // SAFETY: The caller lends the list and the registry.
        unsafe {
            while !parent.is_null() && !(*parent).is_null() {
                let class =
                    unaliased(self.registry, CStr::from_ptr(*parent)).as_ptr();
                let ty = cbm_registry_lookup_type(self.registry, class);
                if !ty.is_null() {
                    let mut inherited = cbm_kotlin_type_members(ty);
                    let visible = cbm_registry_lookup_type(
                        self.registry,
                        inherited_fields_name(self.arena, class),
                    );
                    inherited.field_names = ptr::null();
                    if !visible.is_null() {
                        let visible = cbm_kotlin_type_members(visible);
                        inherited.field_names = visible.field_names;
                        inherited.field_types = visible.field_types;
                    }
                    self.class(class, inherited, depth);
                }
                parent = parent.add(1);
            }
        }
    }
}

/// # Safety
/// The caller supplies a live context, registry, arena, and declaration tree.
/// The view points to context slots shared with resolver callbacks. Non-null
/// function and receiver names are live C strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_process_function_body(
    ctx: *mut KotlinContext,
    view: &FunctionBodyView,
    declaration: &RawNode,
    function: *const c_char,
    receiver: *const c_char,
) {
    // SAFETY: Context slots, tree nodes, and the registry all remain live.
    unsafe {
        let old_function = *view.function;
        let old_class = *view.class;
        let old_this = *view.this_type;
        let old_super = *view.super_type;
        let old_super_name = *view.super_name;

        *view.function = function;
        let members = if receiver.is_null() {
            None
        } else {
            *view.this_type = cbm_type_named(view.arena.cast(), receiver);
            let ty = cbm_registry_lookup_type(view.registry, receiver);
            if ty.is_null() {
                None
            } else {
                let members = cbm_kotlin_type_members(ty);
                if !members.embedded_types.is_null()
                    && !(*members.embedded_types).is_null()
                {
                    *view.super_name = *members.embedded_types;
                    *view.super_type =
                        cbm_type_named(view.arena.cast(), *view.super_name);
                }
                Some(members)
            }
        };
        let declaration_node = BorrowedNode::from_root(declaration);

        *view.scope = cbm_scope_push(view.arena, *view.scope);
        cbm_kotlin_bind_function_parameters(
            ctx,
            view.arena,
            *view.scope,
            *view.this_type,
            declaration,
        );
        // The arguments of `this(...)` and `super(...)` see no property.
        if let Some(call) =
            child_kind(declaration_node, c"constructor_delegation_call")
        {
            cbm_kotlin_resolve_call_child(ctx, call.as_raw());
        }
        if let Some(members) = members
            && !(*view.scope).is_null()
        {
            let binder = PropertyBinder {
                ctx,
                arena: view.arena,
                registry: view.registry,
                scope: *view.scope,
            };
            binder.class(receiver, members, PARENT_DEPTH);
        }

        if let Some(body) = body_node(declaration_node) {
            match body.kind().to_bytes() {
                b"block" | b"statements" => {
                    cbm_kotlin_visit_block_statements(ctx, body.as_raw())
                }
                b"function_body" => {
                    for child in body.named_children() {
                        if matches!(
                            child.kind().to_bytes(),
                            b"block" | b"statements"
                        ) {
                            cbm_kotlin_visit_block_statements(
                                ctx,
                                child.as_raw(),
                            );
                        } else {
                            cbm_kotlin_resolve_call_child(ctx, child.as_raw());
                            cbm_kotlin_eval_expression_type(ctx, child.as_raw());
                        }
                    }
                }
                _ => {
                    cbm_kotlin_resolve_call_child(ctx, body.as_raw());
                    cbm_kotlin_eval_expression_type(ctx, body.as_raw());
                }
            }
        }

        *view.scope = cbm_scope_pop(*view.scope);
        *view.function = old_function;
        *view.class = old_class;
        *view.this_type = old_this;
        *view.super_type = old_super;
        *view.super_name = old_super_name;
    }
}
