//! Register a file's C-family definitions ahead of its resolver walk.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::size_of;
use std::ptr::null;

use crate::c_cross_definitions::cbm_rust_c_parse_signature_param_types;
use crate::ffi_output::{c_str, written};
use crate::go_eval::native::{Type, cbm_type_func};
use crate::native_type_registry::{
    Arena, RegisteredType, cbm_arena_alloc, cbm_arena_sprintf,
};
use crate::ts_relater::terminated;

type Name = *const c_char;
type Names = *const Name;
type Types = *const Type;

#[repr(C)]
struct Definition {
    name: Name,
    short: Name,
    label: Name,
    parent: Name,
    bases: Names,
    raw_return: Name,
    returns: Names,
    params: Names,
    param_count: c_int,
}

#[repr(C)]
struct Fields {
    row: *mut RegisteredType,
    names: Names,
    types: Types,
}

#[repr(C)]
struct Context {
    native: *mut c_void,
    arena: *mut Arena,
    module: Name,
    add_type: unsafe extern "C" fn(*mut c_void, Name, Name, Names),
    find_fields: unsafe extern "C" fn(*mut c_void, Name) -> Fields,
    set_fields: unsafe extern "C" fn(*mut RegisteredType, Names, Types),
    add_function: unsafe extern "C" fn(*mut c_void, Name, Name, Name, Type),
}

unsafe extern "C" {
    fn cbm_rust_c_parse_return_type_text(
        arena: *mut c_void,
        text: Name,
        module: Name,
    ) -> Type;
}

impl Context {
    unsafe fn bases(&self, list: Names) -> Names {
        // SAFETY: C lends a terminated list of terminated base names.
        unsafe {
            let count = terminated(list).count();
            if count == 0 {
                return null();
            }
            let bases =
                cbm_arena_alloc(self.arena, (count + 1) * size_of::<Name>())
                    .cast::<Name>();
            if bases.is_null() {
                return null();
            }
            for (i, base) in terminated(list).enumerate() {
                let qualified = if !libc::strchr(base, b'.'.into()).is_null()
                    || !libc::strstr(base, c_str(c"::")).is_null()
                {
                    base
                } else {
                    cbm_arena_sprintf(
                        self.arena,
                        c_str(c"%s.%s"),
                        self.module,
                        base,
                    )
                };
                bases.add(i).write(qualified);
            }
            bases.add(count).write(null());
            written(bases, count + 1);
            bases
        }
    }

    unsafe fn parse(&self, name: Name) -> Type {
        // SAFETY: The definition lends the terminated name and uses the current module.
        unsafe {
            cbm_rust_c_parse_return_type_text(
                self.arena.cast(),
                name,
                self.module,
            )
        }
    }

    unsafe fn field(&self, def: &Definition) {
        // SAFETY: The registry owns both the existing row and the new initialized arrays.
        unsafe {
            if def.parent.is_null() || def.raw_return.is_null() {
                return;
            }
            let fields = (self.find_fields)(self.native, def.parent);
            if fields.row.is_null() {
                return;
            }
            let len = terminated(fields.names).count();
            let names =
                cbm_arena_alloc(self.arena, (len + 2) * size_of::<Name>())
                    .cast::<Name>();
            let types =
                cbm_arena_alloc(self.arena, (len + 2) * size_of::<Type>())
                    .cast::<Type>();
            if names.is_null() || types.is_null() {
                return;
            }
            for i in 0..len {
                names.add(i).write(*fields.names.add(i));
                let ty = if fields.types.is_null() {
                    null()
                } else {
                    *fields.types.add(i)
                };
                types.add(i).write(ty);
            }
            names.add(len).write(def.short);
            types.add(len).write(self.parse(def.raw_return));
            names.add(len + 1).write(null());
            types.add(len + 1).write(null());
            written(names, len + 2);
            written(types, len + 2);
            (self.set_fields)(fields.row, names, types);
        }
    }

    unsafe fn returns(&self, def: &Definition) -> Types {
        // SAFETY: The definition lends its original return spellings. C owns the parsed rows.
        unsafe {
            if !def.raw_return.is_null() && *def.raw_return != 0 {
                let returns = cbm_arena_alloc(self.arena, 2 * size_of::<Type>())
                    .cast::<Type>();
                if !returns.is_null() {
                    returns.write(self.parse(def.raw_return));
                    returns.add(1).write(null());
                    written(returns, 2);
                }
                return returns;
            }
            let count = terminated(def.returns).count();
            if count == 0 {
                return null();
            }
            let returns =
                cbm_arena_alloc(self.arena, (count + 1) * size_of::<Type>())
                    .cast::<Type>();
            if returns.is_null() {
                return null();
            }
            for (i, text) in terminated(def.returns).enumerate() {
                returns.add(i).write(self.parse(text));
            }
            returns.add(count).write(null());
            written(returns, count + 1);
            returns
        }
    }

    unsafe fn function(&self, def: &Definition, method: bool) {
        // SAFETY: C borrows rows and owns the registry and every published signature.
        unsafe {
            let returns = self.returns(def);
            let params = cbm_rust_c_parse_signature_param_types(
                self.arena,
                def.params,
                def.param_count,
                self.module,
            );
            let signature =
                cbm_type_func(self.arena.cast(), null(), params, returns);
            let receiver = if method { def.parent } else { null() };
            if !receiver.is_null()
                && (self.find_fields)(self.native, receiver).row.is_null()
            {
                let dot = libc::strrchr(receiver, b'.'.into());
                let short = if dot.is_null() { receiver } else { dot.add(1) };
                (self.add_type)(self.native, receiver, short, null());
            }
            (self.add_function)(
                self.native,
                def.name,
                def.short,
                receiver,
                signature,
            );
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_register_local_definition(
    ctx: &Context,
    def: &Definition,
) {
    if def.name.is_null() || def.short.is_null() || def.label.is_null() {
        return;
    }
    // SAFETY: C lends the definition and native registry storage for one row.
    unsafe {
        match CStr::from_ptr(def.label).to_bytes() {
            b"Class" | b"Type" => (ctx.add_type)(
                ctx.native,
                def.name,
                def.short,
                ctx.bases(def.bases),
            ),
            b"Field" => ctx.field(def),
            b"Function" => ctx.function(def, false),
            b"Method" => ctx.function(def, true),
            _ => {}
        }
    }
}
