//! Register Python source and cross-file definitions in the native registry.

use std::alloc::Layout;
use std::ffi::{CStr, c_char, c_int};
use std::mem::offset_of;
use std::ptr;

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_named};
use crate::native_type_registry::{Arena, cbm_arena_alloc};
use crate::node_helpers::cbm_arena_strndup;

type Names = *mut *const c_char;
type Types = *mut Type;

unsafe fn arena_array<T>(arena: *mut Arena, count: usize) -> *mut T {
    let Ok(layout) = Layout::array::<T>(count) else {
        return ptr::null_mut();
    };
    // SAFETY: The caller supplies a live arena. All uses allocate pointers.
    unsafe { cbm_arena_alloc(arena, layout.size()).cast() }
}

unsafe fn split_pipe(
    arena: *mut Arena,
    text: *const c_char,
) -> Option<(*mut *mut c_char, usize)> {
    if text.is_null() {
        return None;
    }
    // SAFETY: The caller supplies a live C string and arena.
    let text = unsafe { CStr::from_ptr(text) }.to_bytes();
    if text.is_empty() {
        return None;
    }

    let parts = text.split(|&byte| byte == b'|');
    let count = parts.clone().count();
    // SAFETY: There is one slot per part plus a null terminator.
    let rows = unsafe { arena_array::<*mut c_char>(arena, count + 1) };
    if rows.is_null() {
        return None;
    }
    // SAFETY: Each part borrows the input C string. The arena owns the copies.
    unsafe {
        for (i, part) in parts.enumerate() {
            let row = cbm_arena_strndup(
                arena.cast(),
                part.as_ptr().cast(),
                part.len(),
            );
            if row.is_null() {
                return None;
            }
            rows.add(i).write(row);
        }
        rows.add(count).write(ptr::null_mut());
        ffi_output::written(rows, count + 1);
    }
    Some((rows, count))
}

/// # Safety
/// The arena stays live while C reads the returned list. A non-null input
/// points to a NUL-terminated string for this call.
unsafe fn split_names(arena: *mut Arena, text: *const c_char) -> Names {
    // SAFETY: The input and arena follow the split helper's requirements.
    unsafe { split_pipe(arena, text) }
        .map_or(ptr::null_mut(), |(rows, _)| rows.cast())
}

/// # Safety
/// The arena stays live while C reads the returned lists. A non-null input
/// points to a NUL-terminated string.
unsafe fn split_field_defs(
    arena: *mut Arena,
    text: *const c_char,
) -> (Names, Types) {
    // SAFETY: The caller supplies the live arena and text.
    unsafe {
        let Some((rows, count)) = split_pipe(arena, text) else {
            return (ptr::null_mut(), ptr::null_mut());
        };
        let names = arena_array::<*const c_char>(arena, count + 1);
        let types = arena_array::<Type>(arena, count + 1);
        if names.is_null() || types.is_null() {
            return (ptr::null_mut(), ptr::null_mut());
        }
        let mut kept = 0;
        for i in 0..count {
            let row = rows.add(i).read();
            let bytes = CStr::from_ptr(row).to_bytes();
            let Some(colon) = bytes.iter().position(|&byte| byte == b':') else {
                continue;
            };
            if colon == 0 || colon + 1 == bytes.len() {
                continue;
            }
            // Each row is our own arena copy. Keep its name in place.
            let separator = row.add(colon);
            separator.write(0);
            names.add(kept).write(row);
            types
                .add(kept)
                .write(cbm_type_named(arena.cast(), separator.add(1)));
            kept += 1;
        }
        if kept > 0 {
            names.add(kept).write(ptr::null());
            types.add(kept).write(ptr::null());
            ffi_output::written(names, kept + 1);
            ffi_output::written(types, kept + 1);
            return (names, types);
        }
    }
    (ptr::null_mut(), ptr::null_mut())
}

type Name = *const c_char;
type Qualify = unsafe extern "C" fn(*mut Arena, Name, Name) -> Name;
type Parse = unsafe extern "C" fn(*mut Arena, Name, Name) -> Type;

fn trim_spaces(mut text: &[u8]) -> &[u8] {
    while text.first() == Some(&b' ') {
        text = &text[1..];
    }
    while text.last() == Some(&b' ') {
        text = &text[..text.len() - 1];
    }
    text
}

fn source_base_tokens(mut text: &[u8]) -> impl Iterator<Item = &[u8]> {
    while matches!(text.first(), Some(b'(' | b' ')) {
        text = &text[1..];
    }
    while matches!(text.last(), Some(b')' | b' ')) {
        text = &text[..text.len() - 1];
    }
    let mut start = 0;
    let mut depth = 0;
    text.iter()
        .copied()
        .chain(std::iter::once(b','))
        .enumerate()
        .filter_map(move |(index, byte)| match byte {
            b'[' | b'(' => {
                depth += 1;
                None
            }
            b']' | b')' => {
                depth -= 1;
                None
            }
            b',' if depth == 0 => {
                let candidate = trim_spaces(&text[start..index]);
                start = index + 1;
                let end = candidate
                    .iter()
                    .position(|&byte| byte == b'[')
                    .unwrap_or(candidate.len());
                let name = &candidate[..end];
                (!name.is_empty() && !name.contains(&b'=')).then_some(name)
            }
            _ => None,
        })
}

unsafe fn source_bases(
    arena: *mut Arena,
    mut source: *const Name,
    module: Name,
    qualify: Qualify,
) -> Names {
    if source.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: The native definition supplies a terminated array of live strings.
    unsafe {
        let mut capacity = 8;
        let mut result = arena_array::<Name>(arena, capacity + 1);
        if result.is_null() {
            return result;
        }
        let mut count = 0;
        while !source.read().is_null() {
            let raw = CStr::from_ptr(source.read()).to_bytes();
            source = source.add(1);
            for base in source_base_tokens(raw) {
                let copy = cbm_arena_strndup(
                    arena.cast(),
                    base.as_ptr().cast(),
                    base.len(),
                );
                if copy.is_null() {
                    continue;
                }
                if count >= capacity {
                    let grown = arena_array::<Name>(arena, capacity * 2 + 1);
                    if !grown.is_null() {
                        ptr::copy_nonoverlapping(result, grown, count);
                        result = grown;
                        capacity *= 2;
                    }
                }
                if count < capacity {
                    let name: Name = if base.contains(&b'.') {
                        copy
                    } else {
                        qualify(arena, module, copy)
                    };
                    result.add(count).write(name);
                    count += 1;
                }
            }
        }
        result.add(count).write(ptr::null());
        ffi_output::written(result, count + 1);
        if count == 0 { ptr::null_mut() } else { result }
    }
}

unsafe fn source_return_types(
    arena: *mut Arena,
    full: Name,
    extracted: *const Name,
    module: Name,
    parse: Parse,
) -> Types {
    // SAFETY: Native lends the full annotation and terminated list for this call.
    unsafe {
        let annotation = if full.is_null() {
            &[]
        } else {
            CStr::from_ptr(full).to_bytes()
        };
        let use_extracted = !annotation.contains(&b'[')
            && !extracted.is_null()
            && !extracted.read().is_null();
        let mut count = 0;
        if use_extracted {
            while !extracted.add(count).read().is_null() {
                count += 1;
            }
        } else if !annotation.is_empty() {
            count = 1;
        }
        if count == 0 {
            return ptr::null_mut();
        }
        let result = arena_array::<Type>(arena, count + 1);
        if result.is_null() {
            return result;
        }
        for i in 0..count {
            let name = if use_extracted {
                extracted.add(i).read()
            } else {
                full
            };
            result.add(i).write(parse(arena, name, module));
        }
        result.add(count).write(ptr::null());
        ffi_output::written(result, count + 1);
        result
    }
}

// Matches CBMLSPDef, including the fields used by other languages.
#[repr(C)]
pub(crate) struct CrossDefinition {
    pub(crate) qualified: Name,
    name: Name,
    pub(crate) label: Name,
    receiver: Name,
    pub(crate) module: Name,
    pub(crate) returns: Name,
    pub(crate) bases: Name,
    pub(crate) fields: Name,
    methods: Name,
    pub(crate) params: *const Name,
    pub(crate) param_count: c_int,
    interface: bool,
    _type_param_count: u8,
    _partial: bool,
    pub(crate) language: c_int,
    pub(crate) namespace: Name,
    _trait: Name,
    _impl_relation: bool,
    _abstract: bool,
    decorators: *const Name,
    _signature: Name,
    _alias: Name,
    _extension_of: Name,
    pub(crate) private: bool,
    pub(crate) nested: bool,
    _min_args: c_int,
    _max_args: c_int,
    _member_args: u32,
    pub(crate) usings: Name,
    pub(crate) lambda_receiver: Name,
    pub(crate) lambda_it: Name,
    _parameter_names: Name,
    _companion_of: Name,
    _file_path: Name,
}

// `py_lsp.c` checks the same numbers for CBMLSPDef.
const _: () = assert!(
    size_of::<usize>() != 8
        || (size_of::<CrossDefinition>() == 216
            && offset_of!(CrossDefinition, param_count) == 80
            && offset_of!(CrossDefinition, interface) == 84
            && offset_of!(CrossDefinition, language) == 88
            && offset_of!(CrossDefinition, decorators) == 120
            && offset_of!(CrossDefinition, usings) == 168
            && offset_of!(CrossDefinition, _parameter_names) == 192
            && offset_of!(CrossDefinition, _companion_of) == 200)
);

type Registry = crate::native_type_registry::TypeRegistry;
type KnownTypes = std::ffi::c_void;

#[repr(C)]
struct CrossType {
    qualified: Name,
    name: Name,
    bases: Names,
    fields: Names,
    field_types: Types,
    methods: Names,
    interface: bool,
}

#[repr(C)]
struct CrossFunction {
    qualified: Name,
    name: Name,
    receiver: Name,
    signature: Type,
    decorators: *const Name,
}

#[repr(C)]
struct CrossNative {
    add_type: unsafe extern "C" fn(*mut Registry, *mut KnownTypes, CrossType),
    add_function: unsafe extern "C" fn(*mut Registry, CrossFunction),
    signature: unsafe extern "C" fn(
        *mut Arena,
        Name,
        *const Name,
        *const Name,
        c_int,
        Types,
    ) -> Type,
    qualify: Qualify,
    parse: Parse,
    has_type:
        unsafe extern "C" fn(*const Registry, *const KnownTypes, Name) -> bool,
    finalize: unsafe extern "C" fn(*mut Registry, *mut Arena),
    symbol_scope: unsafe extern "C" fn(*mut Arena, Name, *mut Name) -> bool,
}

impl CrossDefinition {
    fn label(&self) -> &[u8] {
        if self.qualified.is_null()
            || self.name.is_null()
            || self.label.is_null()
        {
            return &[];
        }
        // SAFETY: The caller lends the definition records and their strings.
        unsafe { CStr::from_ptr(self.label).to_bytes() }
    }
}

unsafe fn cross_return_types(arena: *mut Arena, text: Name) -> Types {
    // SAFETY: The native definition owns its return annotation text.
    unsafe {
        let Some((rows, count)) = split_pipe(arena, text) else {
            return ptr::null_mut();
        };
        let result = arena_array::<Type>(arena, count + 1);
        if result.is_null() {
            return result;
        }
        for i in 0..count {
            result
                .add(i)
                .write(cbm_type_named(arena.cast(), rows.add(i).read()));
        }
        result.add(count).write(ptr::null());
        ffi_output::written(result, count + 1);
        result
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_register_cross_defs(
    arena: *mut Arena,
    index_arena: *mut Arena,
    registry: *mut Registry,
    definitions: *const CrossDefinition,
    count: c_int,
    known: *mut KnownTypes,
    python_language: c_int,
    native: &CrossNative,
) -> bool {
    let definitions = if count > 0 {
        // SAFETY: C lends count initialized definition records.
        unsafe { std::slice::from_raw_parts(definitions, count as usize) }
    } else {
        &[]
    };
    // SAFETY: The native registry, borrowed definitions and arenas live throughout both passes.
    unsafe {
        for definition in definitions {
            let interface = match definition.label() {
                b"Interface" | b"Protocol" => true,
                b"Type" | b"Class" => definition.interface,
                _ => continue,
            };
            let bases = split_names(arena, definition.bases);
            let methods = split_names(arena, definition.methods);
            let (fields, field_types) =
                split_field_defs(arena, definition.fields);
            (native.add_type)(
                registry,
                known,
                CrossType {
                    qualified: definition.qualified,
                    name: definition.name,
                    bases,
                    fields,
                    field_types,
                    methods,
                    interface,
                },
            );
        }
        if !index_arena.is_null() {
            (native.finalize)(registry, index_arena);
        }
        for definition in definitions {
            let method = match definition.label() {
                b"Method" => true,
                b"Function" => false,
                _ => continue,
            };
            let returns = cross_return_types(arena, definition.returns);
            let mut module = definition.module;
            if definition.language == python_language
                && !(native.symbol_scope)(arena, definition.module, &mut module)
            {
                return false;
            }
            let signature = (native.signature)(
                arena,
                module,
                ptr::null(),
                definition.params,
                definition.param_count,
                returns,
            );
            let is_receiver = method
                && !definition.receiver.is_null()
                && definition.receiver.read() != 0;
            let receiver = if is_receiver {
                definition.receiver
            } else {
                ptr::null()
            };
            if is_receiver && !(native.has_type)(registry, known, receiver) {
                let full = CStr::from_ptr(receiver).to_bytes();
                let short = full
                    .iter()
                    .rposition(|&byte| byte == b'.')
                    .map_or(receiver, |dot| receiver.add(dot + 1));
                (native.add_type)(
                    registry,
                    known,
                    CrossType {
                        qualified: receiver,
                        name: short,
                        bases: ptr::null_mut(),
                        fields: ptr::null_mut(),
                        field_types: ptr::null_mut(),
                        methods: ptr::null_mut(),
                        interface: false,
                    },
                );
            }
            (native.add_function)(
                registry,
                CrossFunction {
                    qualified: definition.qualified,
                    name: definition.name,
                    receiver,
                    signature,
                    decorators: definition.decorators,
                },
            );
        }
    }
    true
}

#[repr(C)]
struct SourceDefinition {
    qualified: Name,
    name: Name,
    label: Name,
    bases: *const Name,
    full_return: Name,
    returns: *const Name,
    param_names: *const Name,
    param_annotations: *const Name,
    param_count: c_int,
    decorators: *const Name,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_register_source_def(
    arena: *mut Arena,
    registry: *mut Registry,
    definition: &SourceDefinition,
    module: Name,
    native: &CrossNative,
) -> bool {
    if definition.qualified.is_null()
        || definition.name.is_null()
        || definition.label.is_null()
    {
        return false;
    }
    // SAFETY: The definition and callbacks borrow live native registry and arena data.
    unsafe {
        match CStr::from_ptr(definition.label).to_bytes() {
            b"Type" | b"Class" => {
                let bases = source_bases(
                    arena,
                    definition.bases,
                    module,
                    native.qualify,
                );
                (native.add_type)(
                    registry,
                    ptr::null_mut(),
                    CrossType {
                        qualified: definition.qualified,
                        name: definition.name,
                        bases,
                        fields: ptr::null_mut(),
                        field_types: ptr::null_mut(),
                        methods: ptr::null_mut(),
                        interface: false,
                    },
                );
            }
            label @ (b"Function" | b"Method") => {
                let returns = source_return_types(
                    arena,
                    definition.full_return,
                    definition.returns,
                    module,
                    native.parse,
                );
                let signature = (native.signature)(
                    arena,
                    module,
                    definition.param_names,
                    definition.param_annotations,
                    definition.param_count,
                    returns,
                );
                let mut receiver: Name = ptr::null();
                if label == b"Method" {
                    let name = CStr::from_ptr(definition.qualified).to_bytes();
                    if let Some(dot) =
                        name.iter().rposition(|&byte| byte == b'.')
                        && dot != 0
                    {
                        receiver = cbm_arena_strndup(
                            arena.cast(),
                            definition.qualified,
                            dot,
                        );
                    }
                }
                (native.add_function)(
                    registry,
                    CrossFunction {
                        qualified: definition.qualified,
                        name: definition.name,
                        receiver,
                        signature,
                        decorators: definition.decorators,
                    },
                );
            }
            _ => return false,
        }
    }
    true
}
