//! Build ordered PHP property tables and look up published property types.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::go_eval::native::Type;
use crate::native_tree::RawNode;
use crate::native_type_registry::{
    Arena, RegisteredType, TypeRegistry, cbm_arena_alloc,
};
use crate::php_class_refinement::collect_class_fields;
use crate::php_doc_class::cbm_php_own_type;
use crate::php_resolver::native::{PhpContext, cbm_php_lookup_type};

#[repr(C)]
pub(crate) struct Fields {
    class: *const c_char,
    names: *mut *const c_char,
    types: *mut Type,
    count: c_int,
    capacity: c_int,
}

#[repr(C)]
pub(crate) struct FieldTable {
    items: *mut Fields,
    count: c_int,
    capacity: c_int,
}

#[repr(C)]
struct FieldView {
    names: *const *const c_char,
    types: *const Type,
}

unsafe extern "C" {
    fn cbm_php_field_view(row: *const RegisteredType) -> FieldView;
    fn cbm_arena_strdup(arena: *mut Arena, text: *const c_char) -> *mut c_char;
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn cbm_php_set_registered_fields(
        row: *mut RegisteredType,
        names: *mut *const c_char,
        types: *mut Type,
    );
}

impl FieldTable {
    fn grow(&mut self, arena: *mut Arena) -> bool {
        let Some(capacity) = self
            .capacity
            .checked_mul(2)
            .map(|capacity| capacity.max(16))
        else {
            return false;
        };
        let allocation = unsafe {
            cbm_arena_alloc(arena, capacity as usize * size_of::<Fields>())
        }
        .cast::<Fields>();
        if allocation.is_null() {
            return false;
        }
        let count = self.count as usize;
        if count != 0 {
            unsafe {
                ptr::copy_nonoverlapping(self.items, allocation, count);
            }
        }
        self.items = allocation;
        self.capacity = capacity;
        true
    }

    fn for_class(&mut self, class: &CStr, arena: *mut Arena) -> *mut Fields {
        for i in 0..self.count as usize {
            let field = unsafe { self.items.add(i) };
            let name = unsafe { (*field).class };
            if !name.is_null() && unsafe { CStr::from_ptr(name) } == class {
                return field;
            }
        }
        if self.count >= self.capacity && !self.grow(arena) {
            return ptr::null_mut();
        }
        let field = unsafe { self.items.add(self.count as usize) };
        let class = unsafe { cbm_arena_strdup(arena, class.as_ptr()) };
        unsafe {
            field.write(Fields {
                class,
                names: ptr::null_mut(),
                types: ptr::null_mut(),
                count: 0,
                capacity: 0,
            });
        }
        self.count += 1;
        field
    }
}

impl Fields {
    fn grow(&mut self, arena: *mut Arena) -> bool {
        let Some(capacity) =
            self.capacity.checked_mul(2).map(|capacity| capacity.max(8))
        else {
            return false;
        };
        let span = capacity as usize + 1;
        let names =
            unsafe { cbm_arena_alloc(arena, span * size_of::<*const c_char>()) }
                .cast::<*const c_char>();
        let types = unsafe { cbm_arena_alloc(arena, span * size_of::<Type>()) }
            .cast::<Type>();
        if names.is_null() || types.is_null() {
            return false;
        }
        if self.count != 0 {
            let count = self.count as usize;
            unsafe {
                ptr::copy_nonoverlapping(self.names, names, count);
                ptr::copy_nonoverlapping(self.types, types, count);
            }
        }
        self.names = names;
        self.types = types;
        self.capacity = capacity;
        true
    }

    fn append(&mut self, arena: *mut Arena, name: &CStr, ty: Type) {
        for i in 0..self.count as usize {
            let existing = unsafe { *self.names.add(i) };
            if !existing.is_null() && unsafe { CStr::from_ptr(existing) } == name
            {
                return;
            }
        }
        let grow = self.count >= self.capacity;
        if grow && !self.grow(arena) {
            return;
        }
        let i = self.count as usize;
        self.count += 1;
        let start = if grow { 0 } else { i };
        let count = i + 2 - start;
        unsafe {
            self.names
                .add(i)
                .write(cbm_arena_strdup(arena, name.as_ptr()));
            self.types.add(i).write(ty);
            self.names.add(i + 1).write(ptr::null());
            self.types.add(i + 1).write(ptr::null());
            cbm_ffi_mark_written(
                self.names.add(start).cast(),
                count * size_of::<*const c_char>(),
            );
            cbm_ffi_mark_written(
                self.types.add(start).cast(),
                count * size_of::<Type>(),
            );
        }
    }
}

/// # Safety
/// The table, class name, and arena are valid for the file. The table owns the
/// returned row and may move it when a later insertion grows the table.
pub(crate) unsafe fn fields_for(
    table: &mut FieldTable,
    class: *const c_char,
    arena: *mut Arena,
) -> *mut Fields {
    table.for_class(unsafe { CStr::from_ptr(class) }, arena)
}

/// # Safety
/// Non-null fields and name borrow the table and a terminated name. The
/// arena and type remain live for the file.
pub(crate) unsafe fn add_field(
    fields: *mut Fields,
    arena: *mut Arena,
    name: *const c_char,
    ty: Type,
) {
    if fields.is_null() || name.is_null() || ty.is_null() {
        return;
    }
    unsafe {
        (*fields).append(arena, CStr::from_ptr(name), ty);
    }
}

/// # Safety
/// The finished field table and its arena are live alongside the registry.
unsafe fn publish_fields(table: &FieldTable, reg: *mut TypeRegistry) {
    for i in 0..table.count as usize {
        let fields = unsafe { &*table.items.add(i) };
        if fields.count == 0 || fields.class.is_null() {
            continue;
        }
        let row = unsafe { cbm_php_own_type(reg, fields.class) };
        if !row.is_null() {
            unsafe {
                cbm_php_set_registered_fields(row, fields.names, fields.types)
            };
        }
    }
}

/// # Safety
/// The context and names borrow the file and registry for this lookup.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_field_type(
    ctx: *const PhpContext,
    class: *const c_char,
    name: *const c_char,
) -> Type {
    let row = unsafe { cbm_php_lookup_type(&*ctx, class) };
    let fields = unsafe { cbm_php_field_view(row) };
    if name.is_null() || fields.names.is_null() || fields.types.is_null() {
        return ptr::null();
    }
    let name = unsafe { CStr::from_ptr(name) };
    for i in 0.. {
        let field = unsafe { *fields.names.add(i) };
        if field.is_null() {
            break;
        }
        if unsafe { CStr::from_ptr(field) } == name {
            return unsafe { *fields.types.add(i) };
        }
    }
    ptr::null()
}

/// # Safety
/// The caller lends the live PHP context, registry, and syntax tree.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_refine_fields(
    ctx: *mut PhpContext,
    reg: *mut TypeRegistry,
    root: &RawNode,
) {
    if ctx.is_null() || reg.is_null() || root.is_null() {
        return;
    }
    let mut table = FieldTable {
        items: ptr::null_mut(),
        count: 0,
        capacity: 0,
    };
    unsafe {
        collect_class_fields(ctx, reg, root, &mut table);
        publish_fields(&table, reg);
    }
}
