//! Materialize C-family cross-file definitions in the native registry.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::size_of;
use std::ptr::{self, null};

use crate::ffi_output::{write, written};
use crate::go_eval::native::{TYPE_FUNC, Type, cbm_type_func};
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_arena_alloc, cbm_arena_strndup,
    cbm_type_materialize_signature_params,
};

type Name = *const c_char;
type Names = *const Name;
type Types = *const Type;

#[repr(C)]
struct Definition {
    name: Name,
    short: Name,
    label: Name,
    receiver: Name,
    module: Name,
    returns: Name,
    bases: Name,
    fields: Name,
    params: Names,
    param_count: c_int,
    interface: bool,
}

#[repr(C)]
struct Registry {
    arena: *mut Arena,
    registry: *mut TypeRegistry,
    module: Name,
    add_type: unsafe extern "C" fn(
        *mut TypeRegistry,
        &Definition,
        Names,
        Names,
        Types,
    ),
    add_func: unsafe extern "C" fn(*mut TypeRegistry, &Definition, Type),
}

unsafe extern "C" {
    fn cbm_rust_c_parse_return_type_text(
        arena: *mut c_void,
        text: Name,
        module: Name,
    ) -> Type;
}

unsafe extern "C" fn parse_parameter(
    arena: *mut Arena,
    text: Name,
    data: *mut c_void,
) -> Type {
    // SAFETY: The materializer borrows the module name and arena through this call.
    unsafe { cbm_rust_c_parse_return_type_text(arena.cast(), text, data.cast()) }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_c_parse_signature_param_types(
    arena: *mut Arena,
    texts: Names,
    count: c_int,
    module: Name,
) -> Types {
    // SAFETY: C lends the counted slots and optional terminated module name.
    unsafe {
        cbm_type_materialize_signature_params(
            arena,
            texts,
            count,
            parse_parameter,
            module.cast_mut().cast(),
        )
    }
}

unsafe fn segments(mut cursor: Name) -> impl Iterator<Item = (Name, usize)> {
    std::iter::from_fn(move || {
        // SAFETY: Each cursor is a suffix of the original NUL-terminated string.
        unsafe {
            if cursor.is_null() || *cursor == 0 {
                return None;
            }
            let start = cursor;
            let separator = libc::strchr(cursor, b'|'.into());
            if separator.is_null() {
                cursor = null();
                Some((start, libc::strlen(start)))
            } else {
                cursor = separator.add(1);
                Some((start, separator.offset_from(start) as usize))
            }
        }
    })
}

impl Registry {
    unsafe fn copy<T: Copy>(&self, rows: &[T]) -> *const T {
        // SAFETY: C owns the arena and reads only initialized, marked slots.
        unsafe {
            let out = cbm_arena_alloc(self.arena, std::mem::size_of_val(rows))
                .cast::<T>();
            if !out.is_null() {
                ptr::copy_nonoverlapping(rows.as_ptr(), out, rows.len());
                written(out, rows.len());
            }
            out
        }
    }

    unsafe fn bases(&self, text: Name) -> Names {
        // SAFETY: The definition lends terminated base names into this pass.
        unsafe {
            let mut values = [null(); 32];
            let mut count = 0;
            for (part, len) in segments(text).take(31) {
                values[count] = cbm_arena_strndup(self.arena, part, len);
                count += 1;
            }
            if count == 0 {
                null()
            } else {
                self.copy(&values[..=count])
            }
        }
    }

    unsafe fn fields(&self, text: Name, module: Name) -> (Names, Types) {
        if text.is_null() {
            return (null(), null());
        }
        // SAFETY: The field string and arena live until the owner row is registered.
        unsafe {
            let mut capacity = 1;
            let mut cursor = text;
            while *cursor != 0 {
                if (*cursor).to_ne_bytes()[0] == b'|' {
                    capacity += 1;
                }
                cursor = cursor.add(1);
            }
            let names =
                cbm_arena_alloc(self.arena, (capacity + 1) * size_of::<Name>())
                    .cast::<Name>();
            let types =
                cbm_arena_alloc(self.arena, (capacity + 1) * size_of::<Type>())
                    .cast::<Type>();
            if names.is_null() || types.is_null() {
                return (null(), null());
            }
            let mut count = 0;
            for (part, len) in segments(text) {
                let pair = cbm_arena_strndup(self.arena, part, len);
                if pair.is_null() {
                    continue;
                }
                let colon = libc::strchr(pair, b':'.into());
                if colon.is_null() {
                    continue;
                }
                write(colon, 0);
                names.add(count).write(pair);
                types.add(count).write(cbm_rust_c_parse_return_type_text(
                    self.arena.cast(),
                    colon.add(1),
                    module,
                ));
                count += 1;
            }
            if count == 0 {
                return (null(), null());
            }
            names.add(count).write(null());
            types.add(count).write(null());
            written(names, count + 1);
            written(types, count + 1);
            (names, types)
        }
    }

    unsafe fn signature(&self, definition: &Definition, module: Name) -> Type {
        // SAFETY: Native constructors copy the initialized return and parameter vectors.
        unsafe {
            let mut values = [null(); 16];
            let mut count = 0;
            for (part, len) in segments(definition.returns).take(15) {
                let text = cbm_arena_strndup(self.arena, part, len);
                values[count] = cbm_rust_c_parse_return_type_text(
                    self.arena.cast(),
                    text,
                    module,
                );
                count += 1;
            }
            let returns = if count == 0 {
                null()
            } else {
                self.copy(&values[..=count])
            };
            let initial =
                cbm_type_func(self.arena.cast(), null(), null(), returns);
            let params = cbm_rust_c_parse_signature_param_types(
                self.arena,
                definition.params,
                definition.param_count,
                module,
            );
            let returns = initial
                .as_ref()
                .filter(|ty| ty.kind == TYPE_FUNC)
                .map_or(null(), |ty| ty.data.signature.returns);
            cbm_type_func(self.arena.cast(), null(), params, returns)
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_register_cross_definition(
    registry: &Registry,
    definition: &Definition,
) {
    if definition.name.is_null()
        || definition.short.is_null()
        || definition.label.is_null()
    {
        return;
    }
    let module = if definition.module.is_null() {
        registry.module
    } else {
        definition.module
    };
    // SAFETY: C lends a live row, arena, and storage callbacks.
    unsafe {
        match CStr::from_ptr(definition.label).to_bytes() {
            b"Class" | b"Type" | b"Interface" => {
                let bases = registry.bases(definition.bases);
                let (fields, types) = registry.fields(definition.fields, module);
                (registry.add_type)(
                    registry.registry,
                    definition,
                    bases,
                    fields,
                    types,
                );
            }
            b"Function" | b"Method" => {
                let signature = registry.signature(definition, module);
                (registry.add_func)(registry.registry, definition, signature);
            }
            _ => {}
        }
    }
}
