//! Rebuild file-local Java signatures from the AST, preserving generic types.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{null, null_mut};

use crate::go_eval::native::{
    Type, TypeView, cbm_type_named, cbm_type_slice, cbm_type_unknown, view_type,
};
use crate::java_expression::{Action, cbm_java_eval_expression_action};
use crate::java_type_name::cbm_arena_strdup;
use crate::java_type_node::{
    JavaContext, cbm_arena_sprintf, cbm_ffi_mark_written,
    cbm_java_type_node_text,
};
use crate::java_walk::{
    cbm_java_pop_enclosing_class, cbm_java_push_enclosing_class, type_body,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, TypeRegistry, cbm_arena_alloc};

#[repr(C)]
struct SignatureRow {
    qualified: *const c_char,
    signature: *mut Type,
}

unsafe extern "C" {
    fn cbm_java_signature_row_next(
        ctx: *mut JavaContext,
        registry: *const TypeRegistry,
        qualified: *const c_char,
        previous: c_int,
    ) -> c_int;
    fn cbm_java_signature_row(
        registry: *mut TypeRegistry,
        index: c_int,
    ) -> SignatureRow;
    fn cbm_type_func(
        arena: *mut c_void,
        names: *const *const c_char,
        types: *const Type,
        returns: *const Type,
    ) -> Type;
}

struct Patch {
    ctx: *mut JavaContext,
    registry: *mut TypeRegistry,
    arena: *mut Arena,
    enclosing_class: *mut *const c_char,
}

fn is_class(kind: &CStr) -> bool {
    matches!(
        kind.to_bytes(),
        b"class_declaration"
            | b"interface_declaration"
            | b"enum_declaration"
            | b"record_declaration"
    )
}

impl Patch {
    fn name(&self, node: BorrowedNode<'_>) -> *const c_char {
        // SAFETY: The node belongs to the context's source tree.
        node.field(c"name").map_or(null(), |name| unsafe {
            cbm_java_type_node_text(self.ctx, name.as_raw())
        })
    }

    fn parse_type(&self, node: BorrowedNode<'_>) -> Type {
        // SAFETY: The node and context remain live through type parsing.
        unsafe {
            cbm_java_eval_expression_action(
                self.ctx,
                node.as_raw(),
                Action::ParseType as c_int,
            )
        }
    }

    fn slot(&self, qualified: &CStr, arity: usize) -> *mut Type {
        // SAFETY: The native index yields own registry rows in order.
        // The signature slots remain live while the registry is borrowed.
        unsafe {
            let mut first = null_mut();
            let mut index = -1;
            loop {
                index = cbm_java_signature_row_next(
                    self.ctx,
                    self.registry,
                    qualified.as_ptr(),
                    index,
                );
                if index < 0 {
                    return first;
                }
                let row = cbm_java_signature_row(self.registry, index);
                if row.qualified.is_null()
                    || CStr::from_ptr(row.qualified) != qualified
                {
                    continue;
                }
                if first.is_null() {
                    first = row.signature;
                }
                if let TypeView::Function(signature) = view_type(*row.signature)
                    && signature.params().count() == arity
                {
                    return row.signature;
                }
            }
        }
    }

    fn method(
        &self,
        node: BorrowedNode<'_>,
        class: *const c_char,
        constructor: bool,
    ) {
        let name = self.name(node);
        if name.is_null() {
            return;
        }
        // SAFETY: Names, the native registry, and the tree stay live for this
        // patch. The function constructor copies both lists into its arena.
        unsafe {
            let qualified = cbm_arena_sprintf(
                self.arena.cast(),
                c"%s.%s".as_ptr(),
                class,
                name,
            );
            let Some(params) = node.field(c"parameters") else {
                return;
            };
            if qualified.is_null() {
                return;
            }
            let capacity = params.named_child_count() as usize;
            let types = if capacity == 0 {
                null_mut()
            } else {
                let types = cbm_arena_alloc(
                    self.arena,
                    (capacity + 1) * size_of::<Type>(),
                )
                .cast::<Type>();
                if types.is_null() {
                    return;
                }
                types
            };
            let mut arity = 0;
            for param in params.named_children() {
                let kind = param.kind();
                let spread = kind == c"spread_parameter";
                if !spread && kind != c"formal_parameter" {
                    continue;
                }
                let mut ty = param.field(c"type").map_or_else(
                    || cbm_type_unknown(),
                    |ty| self.parse_type(ty),
                );
                if spread && !ty.is_null() {
                    ty = cbm_type_slice(self.arena.cast(), ty);
                }
                types.add(arity).write(ty);
                arity += 1;
            }
            if !types.is_null() {
                types.add(arity).write(null());
                cbm_ffi_mark_written(
                    types.cast(),
                    (arity + 1) * size_of::<Type>(),
                );
            }

            let slot = self.slot(CStr::from_ptr(qualified), arity);
            if slot.is_null() {
                return;
            }
            let result = if constructor {
                Some(cbm_type_named(self.arena.cast(), class))
            } else {
                node.field(c"type").map(|ty| self.parse_type(ty))
            };
            let returns = [result.unwrap_or(null()), null()];
            let returns = if result.is_some() {
                cbm_ffi_mark_written(
                    returns.as_ptr().cast(),
                    size_of_val(&returns),
                );
                returns.as_ptr()
            } else {
                null()
            };
            *slot = cbm_type_func(self.arena.cast(), null(), types, returns);
        }
    }

    fn class(
        &self,
        node: BorrowedNode<'_>,
        parent: *const c_char,
        module: *const c_char,
    ) {
        if !is_class(node.kind()) {
            return;
        }
        let name = self.name(node);
        if name.is_null() {
            return;
        }
        // SAFETY: All names are native arena strings. The context's class
        // slot stays raw while nested type parsing borrows the context.
        unsafe {
            let prefix = if parent.is_null() {
                if !module.is_null() && *module != 0 {
                    module
                } else {
                    null()
                }
            } else {
                parent
            };
            let class = if prefix.is_null() {
                cbm_arena_strdup(self.arena, name)
            } else {
                cbm_arena_sprintf(
                    self.arena.cast(),
                    c"%s.%s".as_ptr(),
                    prefix,
                    name,
                )
            };
            let Some(body) = type_body(node) else {
                return;
            };
            if class.is_null() {
                return;
            }

            let saved = *self.enclosing_class;
            *self.enclosing_class = class;
            cbm_java_push_enclosing_class(self.ctx, class);
            for child in body.named_children() {
                match child.kind().to_bytes() {
                    b"method_declaration" => self.method(child, class, false),
                    b"constructor_declaration" => {
                        self.method(child, class, true)
                    }
                    _ => self.class(child, class, module),
                }
            }
            cbm_java_pop_enclosing_class(self.ctx);
            *self.enclosing_class = saved;
        }
    }
}

/// # Safety
///
/// C lends a live context, arena, registry, and enclosing-class slot. The
/// non-null node borrows the tree parsed from the context's source.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_patch_signatures(
    ctx: *mut JavaContext,
    registry: *mut TypeRegistry,
    arena: *mut Arena,
    enclosing_class: *mut *const c_char,
    module: *const c_char,
    node: &RawNode,
) {
    let patch = Patch {
        ctx,
        registry,
        arena,
        enclosing_class,
    };
    // SAFETY: The node belongs to the caller's live tree.
    patch.class(unsafe { BorrowedNode::from_root(node) }, null(), module);
}
