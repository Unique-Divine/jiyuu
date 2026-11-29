//! Lookup and registration of Python instance fields.

use std::{
    ffi::{CStr, c_char, c_int},
    mem::size_of,
    ptr::{self, null},
};

use crate::{
    ffi_output,
    go_eval::native::Type,
    native_type_registry::{
        Arena, RegisteredType, TypeRegistry, cbm_arena_alloc,
    },
    node_helpers::cbm_arena_strndup,
    python_expression::Context,
};

#[repr(C)]
#[derive(Clone, Copy)]
struct Field {
    class: *const c_char,
    name: *const c_char,
    ty: Type,
}

#[repr(C)]
struct Overlay {
    rows: *mut Field,
    count: c_int,
    capacity: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RegisteredFields {
    names: *mut *const c_char,
    types: *mut Type,
}

#[repr(C)]
struct LookupView {
    fields: RegisteredFields,
    alias: *const c_char,
    bases: *const *const c_char,
}

#[repr(C)]
struct FieldNative {
    lookup: unsafe extern "C" fn(
        *const TypeRegistry,
        *const c_char,
        *mut LookupView,
    ) -> bool,
    update: unsafe extern "C" fn(
        *mut TypeRegistry,
        *const c_char,
        *mut RegisteredFields,
    ) -> *mut RegisteredType,
    replace: unsafe extern "C" fn(*mut RegisteredType, RegisteredFields),
    disable_proof: unsafe extern "C" fn(Context),
}

/// Iterate through a native NULL-terminated name array. A NULL array is empty.
unsafe fn names(
    mut cursor: *const *const c_char,
) -> impl Iterator<Item = *const c_char> {
    std::iter::from_fn(move || {
        if cursor.is_null() {
            return None;
        }
        // SAFETY: The input is a live, NULL-terminated name array.
        let name = unsafe { cursor.read() };
        if name.is_null() {
            return None;
        }
        cursor = unsafe { cursor.add(1) };
        Some(name)
    })
}

unsafe fn same_name(left: *const c_char, right: *const c_char) -> bool {
    // SAFETY: Both inputs are non-NULL native strings.
    unsafe { CStr::from_ptr(left) == CStr::from_ptr(right) }
}

impl Overlay {
    unsafe fn find(
        &self,
        class: *const c_char,
        name: *const c_char,
    ) -> Option<*mut Field> {
        // SAFETY: The first count rows have initialized entries and live strings.
        unsafe {
            (0..self.count)
                .map(|index| self.rows.add(index as usize))
                .find(|&row| {
                    same_name((*row).class, class)
                        && same_name((*row).name, name)
                })
        }
    }

    unsafe fn register(
        &mut self,
        arena: *mut Arena,
        class: *const c_char,
        name: *const c_char,
        ty: Type,
    ) -> bool {
        // SAFETY: The overlay belongs to this file and its rows are arena-backed.
        unsafe {
            if let Some(row) = self.find(class, name) {
                ffi_output::write(&raw mut (*row).ty, ty);
                return true;
            }
            if self.count >= self.capacity {
                let capacity = if self.capacity == 0 {
                    16
                } else {
                    self.capacity * 2
                };
                let rows: *mut Field = cbm_arena_alloc(
                    arena,
                    capacity as usize * size_of::<Field>(),
                )
                .cast();
                if rows.is_null() {
                    return false;
                }
                if self.count != 0 {
                    ptr::copy_nonoverlapping(
                        self.rows,
                        rows,
                        self.count as usize,
                    );
                    ffi_output::written(rows, self.count as usize);
                }
                self.rows = rows;
                self.capacity = capacity;
            }
            let class = copy_name(arena, class);
            let name = copy_name(arena, name);
            if class.is_null() || name.is_null() {
                return false;
            }
            ffi_output::write(
                self.rows.add(self.count as usize),
                Field { class, name, ty },
            );
            self.count += 1;
            true
        }
    }
}

unsafe fn copy_name(arena: *mut Arena, name: *const c_char) -> *const c_char {
    // SAFETY: The name is a non-NULL native string and arena is live.
    unsafe {
        cbm_arena_strndup(
            arena.cast(),
            name,
            CStr::from_ptr(name).to_bytes().len(),
        )
    }
}

struct FieldLookup<'file> {
    registry: *const TypeRegistry,
    overlay: &'file Overlay,
    native: &'file FieldNative,
    max_depth: c_int,
}

impl FieldLookup<'_> {
    unsafe fn resolve(
        &self,
        class: *const c_char,
        name: *const c_char,
        depth: c_int,
    ) -> Type {
        if depth > self.max_depth {
            return null();
        }
        // SAFETY: The native registry and arena stay live for this traversal.
        unsafe {
            let mut view = std::mem::MaybeUninit::uninit();
            if !(self.native.lookup)(self.registry, class, view.as_mut_ptr()) {
                return null();
            }
            let view = view.assume_init();
            if !view.fields.types.is_null()
                && let Some(index) = names(view.fields.names)
                    .position(|field| same_name(field, name))
            {
                return view.fields.types.add(index).read();
            }
            if let Some(row) = self.overlay.find(class, name)
                && !(*row).ty.is_null()
            {
                return (*row).ty;
            }
            if !view.alias.is_null() {
                let ty = self.resolve(view.alias, name, depth + 1);
                if !ty.is_null() {
                    return ty;
                }
            }
            for base in names(view.bases) {
                let ty = self.resolve(base, name, depth + 1);
                if !ty.is_null() {
                    return ty;
                }
            }
            null()
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_lookup_field(
    registry: *const TypeRegistry,
    overlay: &Overlay,
    native: &FieldNative,
    class: *const c_char,
    name: *const c_char,
    max_depth: c_int,
) -> Type {
    if registry.is_null() || class.is_null() || name.is_null() {
        return null();
    }
    let lookup = FieldLookup {
        registry,
        overlay,
        native,
        max_depth,
    };
    // SAFETY: The C caller supplies the native registry, overlay and live names.
    unsafe { lookup.resolve(class, name, 0) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_register_instance_field(
    ctx: Context,
    arena: *mut Arena,
    registry_head: *mut TypeRegistry,
    overlay: *mut Overlay,
    native: &FieldNative,
    class: *const c_char,
    name: *const c_char,
    ty: Type,
) {
    if class.is_null() || name.is_null() || ty.is_null() {
        return;
    }
    // SAFETY: The context owns the overlay, arena and writable registry head.
    unsafe {
        if let Some(overlay) = overlay.as_mut() {
            let registered = overlay.register(arena, class, name, ty);
            ffi_output::written(overlay, 1);
            if !registered {
                (native.disable_proof)(ctx);
            }
            return;
        }

        let mut fields = std::mem::MaybeUninit::uninit();
        let row = (native.update)(registry_head, class, fields.as_mut_ptr());
        if row.is_null() {
            return;
        }
        let fields = fields.assume_init();
        if !fields.types.is_null()
            && let Some(index) =
                names(fields.names).position(|field| same_name(field, name))
        {
            ffi_output::write(fields.types.add(index), ty);
            return;
        }

        let existing = names(fields.names).count();
        let count = existing + 2;
        let new_names: *mut *const c_char =
            cbm_arena_alloc(arena, count * size_of::<*const c_char>()).cast();
        let new_types: *mut Type =
            cbm_arena_alloc(arena, count * size_of::<Type>()).cast();
        if new_names.is_null() || new_types.is_null() {
            return;
        }
        if existing != 0 {
            ptr::copy_nonoverlapping(fields.names, new_names, existing);
            ptr::copy_nonoverlapping(fields.types, new_types, existing);
        }
        new_names.add(existing).write(copy_name(arena, name));
        new_types.add(existing).write(ty);
        new_names.add(existing + 1).write(null());
        new_types.add(existing + 1).write(null());
        ffi_output::written(new_names, count);
        ffi_output::written(new_types, count);
        (native.replace)(
            row,
            RegisteredFields {
                names: new_names,
                types: new_types,
            },
        );
    }
}
