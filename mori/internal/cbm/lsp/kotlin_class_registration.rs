//! Register Kotlin class and object members in declaration order.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::go_eval::native::Type;
use crate::kotlin_ast_signature::{
    argument_range, cbm_kotlin_ast_signature, child_kind,
};
use crate::kotlin_class_fields::{class_fields, is_private};
use crate::kotlin_companion::companion_alias;
use crate::kotlin_constructors::{SECONDARY, register_source_primary};
use crate::kotlin_declarations::{Declaration, name_child};
use crate::kotlin_destructuring::cbm_kotlin_bind_destructuring;
use crate::kotlin_dsl_receiver::cbm_kotlin_method_dsl_receiver;
use crate::kotlin_function_declaration::cbm_kotlin_register_function_declaration;
use crate::kotlin_inheritance::cbm_kotlin_inheritance;
use crate::kotlin_member_lookup::kt_join_dot;
use crate::kotlin_single_property::cbm_kotlin_bind_single_property;
use crate::kotlin_top_level_property::cbm_kotlin_register_property_declaration;
use crate::kotlin_type_declaration::{
    cbm_kotlin_type_declaration_is_interface, cbm_kotlin_type_declaration_qn,
};
use crate::kotlin_type_node::{KotlinContext, cbm_kotlin_type_node_text};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_arena_alloc, cbm_registry_lookup_method,
};

type Name = *const c_char;

#[repr(C)]
struct DeclarationView {
    arena: *mut Arena,
    package: Name,
    class: *mut Name,
    companion: *mut Name,
}

#[repr(C)]
pub(crate) struct ClassRow {
    pub(crate) qualified: Name,
    pub(crate) short: Name,
    pub(crate) bases: *mut Name,
    pub(crate) fields: *mut Name,
    pub(crate) field_types: *mut Type,
    pub(crate) interface: bool,
    pub(crate) object: bool,
}

#[derive(Clone, Copy)]
enum TypeKind {
    Class,
    Object,
    Companion,
}

unsafe extern "C" {
    pub(crate) fn cbm_kotlin_add_ast_type(
        ctx: *mut KotlinContext,
        row: &ClassRow,
    );
    fn cbm_kotlin_add_ast_member(
        ctx: *mut KotlinContext,
        name: Name,
        qualified: Name,
        owner: Name,
        signature: Type,
        decorators: *mut Name,
        min_args: c_int,
        max_args: c_int,
        private: bool,
    );
}

/// The registry row with the fields that a subclass in the same file can see.
/// The name is no Kotlin identifier, so no lookup from source can find it.
pub(crate) unsafe fn inherited_fields_name(
    arena: *mut Arena,
    class: Name,
) -> Name {
    // SAFETY: The caller lends a live arena and a NUL-terminated name.
    unsafe { kt_join_dot(arena.cast(), class, c"<inherited>".as_ptr()) }
}

unsafe fn short_name(qualified: Name) -> Name {
    // SAFETY: The caller lends a non-null C string.
    let bytes = unsafe { CStr::from_ptr(qualified) }.to_bytes();
    let start = bytes
        .iter()
        .rposition(|&byte| byte == b'.')
        .map_or(0, |dot| dot + 1);
    // SAFETY: The suffix is within the same NUL-terminated allocation.
    unsafe { qualified.add(start) }
}

impl DeclarationView {
    unsafe fn register_type(
        &self,
        ctx: *mut KotlinContext,
        node: BorrowedNode<'_>,
        kind: TypeKind,
    ) {
        // SAFETY: The arena, class slots and tree remain live across registrar callbacks.
        unsafe {
            let parent = *self.class;
            let is_class = matches!(kind, TypeKind::Class);
            let companion = matches!(kind, TypeKind::Companion);
            let prefix = if parent.is_null() && !companion {
                self.package
            } else {
                parent
            };
            let mut qualified = ptr::null();
            if !cbm_kotlin_type_declaration_qn(
                ctx,
                self.arena,
                node.as_raw(),
                prefix,
                companion,
                &mut qualified,
            ) || (is_class && qualified.is_null())
            {
                return;
            }
            let mut row = ClassRow {
                qualified,
                short: if qualified.is_null() {
                    ptr::null()
                } else {
                    short_name(qualified)
                },
                bases: cbm_kotlin_inheritance(
                    ctx,
                    self.arena,
                    node.as_raw(),
                    is_class,
                ),
                fields: ptr::null_mut(),
                field_types: ptr::null_mut(),
                interface: false,
                object: !is_class,
            };
            if is_class {
                row.interface =
                    cbm_kotlin_type_declaration_is_interface(ctx, node.as_raw());
                // The parents of a class do not see its nested classes, but its
                // properties do.
                *self.class = qualified;
                let (fields, inherited) = class_fields(ctx, self.arena, node);
                *self.class = parent;
                row.fields = fields.names;
                row.field_types = fields.types;
                if !inherited.names.is_null() {
                    let name = inherited_fields_name(self.arena, qualified);
                    cbm_kotlin_add_ast_type(
                        ctx,
                        &ClassRow {
                            qualified: name,
                            short: short_name(name),
                            bases: ptr::null_mut(),
                            fields: inherited.names,
                            field_types: inherited.types,
                            interface: false,
                            object: false,
                        },
                    );
                }
            }
            cbm_kotlin_add_ast_type(ctx, &row);
            if companion
                && !qualified.is_null()
                && let Some(alias) =
                    companion_alias(self.arena.cast(), qualified)
            {
                let bases = cbm_arena_alloc(self.arena, 2 * size_of::<Name>())
                    .cast::<Name>();
                if !bases.is_null() {
                    bases.write(qualified);
                    bases.add(1).write(ptr::null());
                }
                cbm_kotlin_add_ast_type(
                    ctx,
                    &ClassRow {
                        qualified: alias,
                        short: short_name(alias),
                        bases,
                        fields: ptr::null_mut(),
                        field_types: ptr::null_mut(),
                        interface: false,
                        object: true,
                    },
                );
            }
            if is_class && !row.interface {
                register_source_primary(ctx, qualified, node);
            }

            let Some(body) = child_kind(node, c"class_body")
                .or_else(|| child_kind(node, c"enum_class_body"))
            else {
                return;
            };
            let previous_class = *self.class;
            let previous_companion = *self.companion;
            *self.class = qualified;
            if companion {
                *self.companion = qualified;
            }
            for member in
                (0..body.named_child_count()).filter_map(|i| body.named_child(i))
            {
                self.register_member(ctx, qualified, member);
            }
            *self.class = previous_class;
            *self.companion = previous_companion;
        }
    }

    unsafe fn register_member(
        &self,
        ctx: *mut KotlinContext,
        owner: Name,
        node: BorrowedNode<'_>,
    ) {
        // SAFETY: Recursive registration borrows the same native context and tree.
        unsafe {
            let (name, method) = match node.kind().to_bytes() {
                b"function_declaration" => {
                    let Some(name) =
                        node.field(c"name").or_else(|| name_child(node))
                    else {
                        return;
                    };
                    let text = cbm_kotlin_type_node_text(ctx, name.as_raw());
                    if text.is_null() {
                        return;
                    }
                    (text.cast_const(), true)
                }
                b"secondary_constructor" => (SECONDARY.as_ptr(), false),
                b"class_declaration" => {
                    self.register_type(ctx, node, TypeKind::Class);
                    return;
                }
                b"companion_object" => {
                    self.register_type(ctx, node, TypeKind::Companion);
                    return;
                }
                b"object_declaration" => {
                    let text = cbm_kotlin_type_node_text(ctx, node.as_raw());
                    let kind = if !text.is_null()
                        && CStr::from_ptr(text)
                            .to_bytes()
                            .windows(9)
                            .any(|window| window == b"companion")
                    {
                        TypeKind::Companion
                    } else {
                        TypeKind::Object
                    };
                    self.register_type(ctx, node, kind);
                    return;
                }
                _ => return,
            };
            let qualified = kt_join_dot(self.arena.cast(), owner, name);
            let signature =
                cbm_kotlin_ast_signature(ctx, self.arena, node.as_raw());
            let decorators = if method {
                cbm_kotlin_method_dsl_receiver(ctx, self.arena, node.as_raw())
            } else {
                ptr::null_mut()
            };
            let (min_args, max_args) = argument_range(ctx, node);
            cbm_kotlin_add_ast_member(
                ctx,
                name,
                qualified,
                owner,
                signature,
                decorators,
                min_args,
                max_args,
                is_private(ctx, node),
            );
        }
    }
}

/// # Safety
/// The declaration borrows the live source tree and context. The scope slots in
/// the view remain writable through recursive registration.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_register_ast_declaration(
    ctx: *mut KotlinContext,
    view: &DeclarationView,
    node: &RawNode,
    kind: Declaration,
) {
    // SAFETY: The native adapter keeps the tree and context alive.
    unsafe {
        match kind {
            Declaration::Class => view.register_type(
                ctx,
                BorrowedNode::from_root(node),
                TypeKind::Class,
            ),
            Declaration::Object => view.register_type(
                ctx,
                BorrowedNode::from_root(node),
                TypeKind::Object,
            ),
            Declaration::Function => cbm_kotlin_register_function_declaration(
                ctx,
                view.arena,
                node,
                view.package,
                *view.class,
            ),
            Declaration::Property => {
                cbm_kotlin_register_property_declaration(ctx, view.arena, node)
            }
        }
    }
}

/// # Safety
/// The arena, registry, and non-null class name remain live for both lookups.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_find_materialized_constructor(
    arena: *mut Arena,
    registry: *const TypeRegistry,
    class: Name,
) -> Name {
    if registry.is_null() || class.is_null() {
        return ptr::null();
    }
    // SAFETY: Both methods borrow the caller's native registry.
    unsafe {
        let name = short_name(class);
        if *name == 0 {
            return ptr::null();
        }
        let secondary =
            cbm_registry_lookup_method(registry, class, SECONDARY.as_ptr());
        if secondary.is_null() {
            return ptr::null();
        }
        // The graph names an explicit secondary constructor after its class.
        kt_join_dot(arena.cast(), class, name)
    }
}

/// # Safety
/// The property borrows the context's tree. The arena, registry, and scope
/// slots remain live for whichever binding helper handles the declaration.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_bind_local_property(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    scope: *mut *mut c_void,
    class: *const Name,
    property: &RawNode,
) {
    // SAFETY: Both binding helpers use the context's live source and scope.
    unsafe {
        let node = BorrowedNode::from_root(property);
        if let Some(variables) = child_kind(node, c"multi_variable_declaration")
        {
            cbm_kotlin_bind_destructuring(
                ctx,
                arena,
                scope,
                property,
                variables.as_raw(),
            );
        } else {
            cbm_kotlin_bind_single_property(
                ctx, arena, registry, scope, class, property,
            );
        }
    }
}
