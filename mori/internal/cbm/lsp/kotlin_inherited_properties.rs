//! Bind the properties that a Kotlin class has or inherits.

use std::collections::HashSet;
use std::ffi::{CStr, CString, c_char, c_void};

use crate::go_eval::native::Type;
use crate::kotlin_class_registration::inherited_fields_name;
use crate::kotlin_member_lookup::{TypeMembers, cbm_kotlin_type_members};
use crate::kotlin_names::visible_class;
use crate::kotlin_type_node::KotlinContext;
use crate::native_scope::cbm_scope_lookup_local;
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_arena_strdup, cbm_registry_lookup_type,
};

const PARENT_DEPTH: u32 = 8;

unsafe extern "C" {
    fn cbm_scope_bind(scope: *mut c_void, name: *const c_char, ty: Type);
    fn cbm_kotlin_copy_method_field_delegate(
        ctx: *mut KotlinContext,
        owner: *const c_char,
        name: *const c_char,
    );
}

struct Binder {
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    scope: *mut c_void,
}

impl Binder {
    /// A name that the scope already has wins: a parameter, or the property
    /// of a nearer class.
    unsafe fn fields(&self, owner: *const c_char, members: &TypeMembers) {
        // SAFETY: Names and types are null-terminated arrays of a registry row.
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
        }
    }

    /// Only parents in the same file count, because others do not say what is
    /// private.
    unsafe fn parents(
        &self,
        owner: *const c_char,
        mut parent: *const *const c_char,
        depth: u32,
        visited: &mut HashSet<CString>,
    ) {
        // SAFETY: The parents are a null-terminated array of live names.
        unsafe {
            while depth > 0 && !parent.is_null() && !(*parent).is_null() {
                let class =
                    visible_class(self.ctx, owner, CStr::from_ptr(*parent));
                let ty = cbm_registry_lookup_type(self.registry, class);
                if !ty.is_null() && visited.insert(CStr::from_ptr(class).into())
                {
                    let visible = cbm_registry_lookup_type(
                        self.registry,
                        inherited_fields_name(self.arena, class),
                    );
                    if !visible.is_null() {
                        self.fields(class, &cbm_kotlin_type_members(visible));
                    }
                    let members = cbm_kotlin_type_members(ty);
                    self.parents(
                        class,
                        members.embedded_types,
                        depth - 1,
                        visited,
                    );
                }
                parent = parent.add(1);
            }
        }
    }
}

/// Bind the properties of a class, then those of its parents.
///
/// # Safety
/// The context, arena, registry and scope are live, and the members belong to
/// the registry's row of the owner.
pub(crate) unsafe fn bind_properties(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    scope: *mut c_void,
    owner: *const c_char,
    members: TypeMembers,
) {
    let binder = Binder {
        ctx,
        arena,
        registry,
        scope,
    };
    // SAFETY: The caller lends all of these for the call.
    unsafe {
        binder.fields(owner, &members);
        binder.parents(
            owner,
            members.embedded_types,
            PARENT_DEPTH,
            &mut HashSet::new(),
        );
    }
}

/// Bind the properties that an object expression inside `owner` inherits.
///
/// # Safety
/// The context, arena, registry and scope are live. The parents are a
/// null-terminated array or null, and the owner is a C string or null.
pub(crate) unsafe fn bind_parents(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    scope: *mut c_void,
    owner: *const c_char,
    parents: *const *const c_char,
) {
    let binder = Binder {
        ctx,
        arena,
        registry,
        scope,
    };
    // SAFETY: The caller lends all of these for the call.
    unsafe { binder.parents(owner, parents, PARENT_DEPTH, &mut HashSet::new()) };
}
