//! Register Kotlin cross-file types, properties, and callable signatures.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::ffi_output;
use crate::go_eval::native::{
    Type, cbm_type_func, cbm_type_named, cbm_type_unknown,
};
use crate::kotlin_companion::companion_alias;
use crate::kotlin_constructors::register_primary;
use crate::kotlin_member_lookup::{kt_join_dot, parameters_name};
use crate::kotlin_signature_types::{
    cbm_kotlin_cross_return_type, cbm_kotlin_signature_parse_type,
};
use crate::native_hash_table::{
    HashTable, cbm_ht_create, cbm_ht_free, cbm_ht_get, cbm_ht_set,
};
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_arena_alloc, cbm_arena_strndup,
    cbm_type_materialize_signature_params,
};

type Name = *const c_char;

#[repr(C)]
pub(crate) struct Definition {
    pub(crate) qualified: Name,
    pub(crate) name: Name,
    pub(crate) label: Name,
    receiver: Name,
    extension_of: Name,
    namespace: Name,
    module: Name,
    returns: Name,
    bases: Name,
    params: *const Name,
    param_count: c_int,
    interface: bool,
    nested: bool,
    min_args: c_int,
    max_args: c_int,
    _lambda_receiver: Name,
    _lambda_it: Name,
    primary: Name,
    parameter_names: Name,
    member_args: u32,
    private: bool,
    companion_of: Name,
}

unsafe extern "C" {
    pub(crate) fn cbm_kotlin_cross_def_at(
        defs: *const c_void,
        index: c_int,
    ) -> Definition;
    fn cbm_type_is_unknown(ty: Type) -> bool;
    fn cbm_kotlin_add_cross_type(
        reg: *mut TypeRegistry,
        name: Name,
        qualified: Name,
        interface: bool,
        nested: bool,
        alias: bool,
        bases: *const Name,
        field_map: *const c_void,
    );
    fn cbm_kotlin_add_cross_func(
        reg: *mut TypeRegistry,
        def: &Definition,
        signature: Type,
    );
}

unsafe extern "C" fn parse_signature_type(
    arena: *mut Arena,
    text: Name,
    ctx: *mut c_void,
) -> Type {
    // SAFETY: The materializer calls this synchronously with a live definition.
    let def = unsafe { &*ctx.cast::<Definition>() };
    unsafe {
        cbm_kotlin_signature_parse_type(
            arena.cast(),
            text,
            def.namespace,
            def.module,
        )
    }
}

unsafe fn signature(arena: *mut Arena, def: &Definition) -> Type {
    // SAFETY: The definition's strings and the output arena remain live.
    unsafe {
        let ret = cbm_kotlin_cross_return_type(
            arena.cast(),
            def.returns,
            def.namespace,
        );
        let params = cbm_type_materialize_signature_params(
            arena,
            def.params,
            def.param_count,
            parse_signature_type,
            ptr::from_ref(def).cast_mut().cast(),
        );
        let mut returns = ptr::null_mut();
        if !ret.is_null() && !cbm_type_is_unknown(ret) {
            returns =
                cbm_arena_alloc(arena, 2 * size_of::<Type>()).cast::<Type>();
            if returns.is_null() {
                return ptr::null();
            }
            returns.write(ret);
            returns.add(1).write(ptr::null());
            ffi_output::written(returns, 2);
        }
        let names = parents(arena, def.parameter_names);
        cbm_type_func(arena.cast(), names, params, returns)
    }
}

/// The parts of a list that `|` separates.
unsafe fn parents(arena: *mut Arena, bases: Name) -> *const Name {
    if bases.is_null() {
        return ptr::null();
    }
    // SAFETY: A non-null bases pointer is a live C string.
    let bases = unsafe { CStr::from_ptr(bases).to_bytes() };
    if bases.is_empty() {
        return ptr::null();
    }
    let parts = bases.split(|&byte| byte == b'|');
    let slots = parts.clone().count() + 1;

    // SAFETY: The arena owns the terminated pointer array and copied names.
    unsafe {
        let names =
            cbm_arena_alloc(arena, slots * size_of::<Name>()).cast::<Name>();
        if names.is_null() {
            return ptr::null();
        }
        let mut len = 0;
        for part in parts.filter(|part| !part.is_empty()) {
            names.add(len).write(cbm_arena_strndup(
                arena,
                part.as_ptr().cast(),
                part.len(),
            ));
            len += 1;
        }
        names.add(len).write(ptr::null());
        ffi_output::written(names, len + 1);
        names
    }
}

/// # Safety
///
/// The registry and arena are live. The definition and non-null field map
/// borrow caller-owned data. Definition names retained by the registry stay
/// live for its lifetime.
unsafe fn register_cross_def(
    reg: *mut TypeRegistry,
    arena: *mut Arena,
    def: &Definition,
    field_map: *const c_void,
) {
    if def.qualified.is_null() || def.name.is_null() || def.label.is_null() {
        return;
    }
    // SAFETY: The callback receives the live registry, arena-backed arrays, and strings.
    unsafe {
        let label = CStr::from_ptr(def.label).to_bytes();
        match label {
            b"Class" | b"Interface" | b"Enum" | b"Type" => {
                let bases = parents(arena, def.bases);
                cbm_kotlin_add_cross_type(
                    reg,
                    def.name,
                    def.qualified,
                    label == b"Interface" || def.interface,
                    def.nested,
                    label == b"Type",
                    bases,
                    field_map,
                );
                if !def.companion_of.is_null()
                    && let Some(alias) =
                        companion_alias(arena.cast(), def.qualified)
                {
                    let bases = parents(arena, def.qualified);
                    let short = c"Companion".as_ptr();
                    cbm_kotlin_add_cross_type(
                        reg,
                        short,
                        alias,
                        false,
                        true,
                        false,
                        bases,
                        ptr::null(),
                    );
                }
                if !def.primary.is_null() {
                    register_primary(
                        reg,
                        arena,
                        def.qualified,
                        CStr::from_ptr(def.primary).to_bytes(),
                    );
                }
            }
            b"Method" | b"Function" | b"Constructor" => {
                let ty = signature(arena, def);
                cbm_kotlin_add_cross_func(reg, def, ty);
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy)]
#[repr(C)]
struct FieldList {
    names: *mut Name,
    types: *mut Type,
    qns: *mut Name,
    count: c_int,
    cap: c_int,
}

impl FieldList {
    // The arena owns all three arrays. Publish them together after allocation.
    unsafe fn grow(&mut self, arena: *mut Arena) -> bool {
        let cap = if self.cap == 0 { 4 } else { self.cap * 2 };
        // SAFETY: The arena is live and the previous arrays hold count entries.
        unsafe {
            let names = cbm_arena_alloc(arena, cap as usize * size_of::<Name>())
                .cast::<Name>();
            let types = cbm_arena_alloc(arena, cap as usize * size_of::<Type>())
                .cast::<Type>();
            let qns = cbm_arena_alloc(arena, cap as usize * size_of::<Name>())
                .cast::<Name>();
            if names.is_null() || types.is_null() || qns.is_null() {
                return false;
            }
            let count = self.count as usize;
            if count > 0 {
                ptr::copy_nonoverlapping(self.names, names, count);
                ptr::copy_nonoverlapping(self.types, types, count);
                ptr::copy_nonoverlapping(self.qns, qns, count);
                ffi_output::written(names, count);
                ffi_output::written(types, count);
                ffi_output::written(qns, count);
            }
            self.names = names;
            self.types = types;
            self.qns = qns;
            self.cap = cap;
            true
        }
    }

    unsafe fn append(
        &mut self,
        arena: *mut Arena,
        name: Name,
        ty: Type,
        qualified: Name,
    ) {
        // SAFETY: The arena, the type and both names are live. The lists have
        // room for the entry and its terminator after any required growth.
        unsafe {
            if self.count + 1 >= self.cap && !self.grow(arena) {
                return;
            }
            let ty = if ty.is_null() {
                cbm_type_named(arena.cast(), ffi_output::c_str(c"kotlin.Any"))
            } else {
                ty
            };
            let i = self.count as usize;
            ffi_output::write(self.names.add(i), name);
            ffi_output::write(self.types.add(i), ty);
            ffi_output::write(self.qns.add(i), qualified);
            self.count += 1;
            ffi_output::write(self.names.add(i + 1), ptr::null());
            ffi_output::write(self.types.add(i + 1), ptr::null());
            ffi_output::write(self.qns.add(i + 1), ptr::null());
        }
    }

    /// Keep what the function in a property takes. A call looks it up with
    /// [`function_parameters_of`](crate::kotlin_member_lookup::function_parameters_of).
    unsafe fn append_parameters(
        &mut self,
        arena: *mut Arena,
        name: Name,
        parameters: Name,
    ) {
        // SAFETY: The arena is live and owns both strings.
        unsafe {
            let name = parameters_name(arena, name);
            let ty = cbm_type_named(arena.cast(), parameters);
            self.append(arena, name, ty, name);
        }
    }
}

/// The fields of a class, with a new list at its first field.
unsafe fn fields_of<'a>(
    map: *mut HashTable,
    arena: *mut Arena,
    class: Name,
) -> Option<&'a mut FieldList> {
    // SAFETY: The map and arena are live, and the map borrows the class name.
    unsafe {
        let fields = cbm_ht_get(map, class).cast::<FieldList>();
        if !fields.is_null() {
            return fields.as_mut();
        }
        let fields: *mut FieldList =
            cbm_arena_alloc(arena, size_of::<FieldList>()).cast();
        if fields.is_null() {
            return None;
        }
        ffi_output::write(
            fields,
            FieldList {
                names: ptr::null_mut(),
                types: ptr::null_mut(),
                qns: ptr::null_mut(),
                count: 0,
                cap: 0,
            },
        );
        cbm_ht_set(map, class, fields.cast());
        fields.as_mut()
    }
}

/// Add the properties of a primary constructor, as `open:pets.Dog|-hid:Dog|~n:Int`. No
/// other file can use a private one. A plain parameter is no property, and the property
/// of a `vararg` is an array of its type.
unsafe fn add_constructor_properties(
    map: *mut HashTable,
    arena: *mut Arena,
    def: &Definition,
) {
    // SAFETY: The definition's strings are live, and the arena copies the names.
    unsafe {
        let list = CStr::from_ptr(def.primary).to_bytes();
        for entry in list.split(|&byte| byte == b'|') {
            let Some(colon) = entry.iter().position(|&byte| byte == b':') else {
                continue;
            };
            let (name, ty) = (&entry[..colon], &entry[colon + 1..]);
            let name = name.strip_prefix(b"=").unwrap_or(name);
            if matches!(name, [] | [b'-' | b'~' | b'*', ..]) {
                continue;
            }
            let copy = |text: &[u8]| {
                cbm_arena_strndup(arena, text.as_ptr().cast(), text.len())
            };
            let name = copy(name);
            let Some(fields) = fields_of(map, arena, def.qualified) else {
                return;
            };
            // A type that is no plain name, such as that of a function, is unknown.
            let function = ty.strip_prefix(b"?");
            let ty = if function.is_some() {
                cbm_type_unknown()
            } else {
                cbm_kotlin_cross_return_type(
                    arena.cast(),
                    copy(ty),
                    def.namespace,
                )
            };
            let qualified = kt_join_dot(arena.cast(), def.qualified, name);
            fields.append(arena, name, ty, qualified);
            if let Some(parameters @ [b'(', ..]) = function {
                fields.append_parameters(arena, name, copy(parameters));
            }
        }
    }
}

unsafe fn bucket_fields(
    arena: *mut Arena,
    defs: *const c_void,
    count: c_int,
) -> *mut HashTable {
    // SAFETY: The caller lends count definition rows and a live arena. The
    // map and arena storage stay live for registration and the resolver walk.
    unsafe {
        let map = cbm_ht_create(64);
        if map.is_null() {
            return map;
        }
        for index in 0..count {
            let def = cbm_kotlin_cross_def_at(defs, index);
            if def.qualified.is_null()
                || def.name.is_null()
                || def.label.is_null()
            {
                continue;
            }
            if !def.primary.is_null() {
                add_constructor_properties(map, arena, &def);
            }
            // The open file has its own private properties from its syntax tree.
            if CStr::from_ptr(def.label) != c"Variable"
                || def.receiver.is_null()
                || *def.receiver == 0
                || def.private
            {
                continue;
            }
            let function =
                !def.returns.is_null() && *def.returns == b'?' as c_char;
            let ty = if function {
                ptr::null()
            } else {
                cbm_kotlin_cross_return_type(
                    arena.cast(),
                    def.returns,
                    def.namespace,
                )
            };
            // The definition row has the name, since a property can have a
            // module-level QN even when its receiver is a class.
            if let Some(fields) = fields_of(map, arena, def.receiver) {
                fields.append(arena, def.name, ty, def.qualified);
                if function {
                    fields.append_parameters(
                        arena,
                        def.name,
                        def.returns.add(1),
                    );
                }
            }
        }
        map
    }
}

/// # Safety
///
/// The arena, registry, and each of the first `count` definition rows are live.
/// Non-null string pointers are NUL-terminated and outlive their use by the
/// registry and returned map. The arena must also outlive those uses.
/// A non-null `out_field_map` is writable and receives a map the caller frees.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_register_lsp_defs(
    arena: *mut Arena,
    reg: *mut TypeRegistry,
    defs: *const c_void,
    count: c_int,
    out_field_map: *mut *mut HashTable,
) {
    // SAFETY: All rows and the optional output slot satisfy the contract above.
    unsafe {
        let fields = bucket_fields(arena, defs, count);
        for index in 0..count {
            let def = cbm_kotlin_cross_def_at(defs, index);
            register_cross_def(reg, arena, &def, fields.cast());
        }
        if out_field_map.is_null() {
            cbm_ht_free(fields);
        } else {
            ffi_output::write(out_field_map, fields);
        }
    }
}

/// # Safety
/// The caller lends the live map and both names. An entry borrows the registry
/// arena and its definition rows.
pub(crate) unsafe fn cross_field_qn(
    map: *const HashTable,
    owner: Name,
    member: Name,
) -> Name {
    if map.is_null() {
        return ptr::null();
    }
    // SAFETY: The native table and its receiver field arrays remain live.
    unsafe {
        let Some(fields) = cbm_ht_get(map, owner).cast::<FieldList>().as_ref()
        else {
            return ptr::null();
        };
        let member = CStr::from_ptr(member);
        for i in 0..fields.count as usize {
            let name = *fields.names.add(i);
            if !name.is_null() && CStr::from_ptr(name) == member {
                return *fields.qns.add(i);
            }
        }
        ptr::null()
    }
}
