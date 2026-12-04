//! Populate per-file and cross-file TypeScript registries from extracted definitions.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{null, null_mut};
use std::slice;

use crate::go_eval::native::Type;
use crate::native_type_registry::{
    Arena, RegisteredType, TypeRegistry, cbm_arena_alloc, cbm_arena_strndup,
    cbm_registry_lookup_type,
};
use crate::ts_relater::terminated;
use crate::ts_type_text::ffi::{cbm_type_func, mark_written};

type Names = *const *const c_char;
type Types = *const Type;

#[repr(C)]
struct Symbol {
    qn: *const c_char,
    name: *const c_char,
    label: *const c_char,
}

impl Symbol {
    unsafe fn label(&self) -> &[u8] {
        if self.qn.is_null() || self.name.is_null() || self.label.is_null() {
            return b"";
        }
        // SAFETY: An extracted definition lends its live label.
        unsafe { CStr::from_ptr(self.label).to_bytes() }
    }
}

#[repr(C)]
struct FileDefinition {
    symbol: Symbol,
    bases: Names,
    raw_return: *const c_char,
    returns: Names,
    param_names: Names,
    param_types: Names,
    ordered_params: Names,
    ordered_count: c_int,
}

#[repr(C)]
struct CrossDefinition {
    symbol: Symbol,
    module: *const c_char,
    embedded: *const c_char,
    fields: *const c_char,
    methods: *const c_char,
    returns: *const c_char,
    ordered_params: Names,
    ordered_count: c_int,
    receiver: *const c_char,
}

#[repr(C)]
struct CrossSelection {
    module: *const c_char,
    ts_only: bool,
    in_ts_family: unsafe extern "C" fn(*const c_void, c_int) -> bool,
    module_of: unsafe extern "C" fn(*const c_void, c_int) -> *const c_char,
}

#[repr(C)]
struct TypeRow {
    qn: *const c_char,
    name: *const c_char,
    embedded: Names,
    fields: Names,
    field_types: Types,
    interface: bool,
}

#[repr(C)]
struct Operations {
    parse:
        unsafe extern "C" fn(*mut Arena, *const c_char, *const c_char) -> Type,
    ordered:
        unsafe extern "C" fn(*mut Arena, Names, c_int, *const c_char) -> Types,
    qualify: unsafe extern "C" fn(
        *mut Arena,
        *const c_char,
        *const c_char,
    ) -> *const c_char,
    add_type: unsafe extern "C" fn(*mut TypeRegistry, *const TypeRow),
    add_func: unsafe extern "C" fn(
        *mut TypeRegistry,
        *const c_char,
        *const c_char,
        *const c_char,
        Type,
        c_int,
    ),
    last_type: unsafe extern "C" fn(*mut TypeRegistry) -> *mut RegisteredType,
    set_methods: unsafe extern "C" fn(*mut RegisteredType, Names, Names),
}

struct Population<'a> {
    arena: *mut Arena,
    registry: *mut TypeRegistry,
    ops: &'a Operations,
}

pub(crate) unsafe fn slots<T>(arena: *mut Arena, len: usize) -> *mut T {
    // SAFETY: The arena belongs to the caller and native allocation aligns pointer slots.
    unsafe { cbm_arena_alloc(arena, len * size_of::<T>()).cast() }
}

pub(crate) unsafe fn finish<T>(
    storage: *mut *const T,
    count: usize,
) -> *const *const T {
    // SAFETY: The caller initialized count slots and reserved the terminator slot.
    unsafe {
        storage.add(count).write(null());
        mark_written(slice::from_raw_parts(storage, count + 1));
        storage
    }
}

pub(crate) unsafe fn array<T>(
    arena: *mut Arena,
    items: impl Iterator<Item = *const T>,
    count: usize,
) -> *const *const T {
    if count == 0 {
        return null();
    }
    // SAFETY: The iterator supplies exactly count arena-owned or borrowed pointers.
    unsafe {
        let storage: *mut *const T = slots(arena, count + 1);
        if storage.is_null() {
            return null();
        }
        for (i, item) in items.enumerate() {
            storage.add(i).write(item);
        }
        finish(storage, count)
    }
}

unsafe fn bytes<'a>(text: *const c_char) -> &'a [u8] {
    if text.is_null() {
        return b"";
    }
    // SAFETY: The caller borrows a definition or arena string for the duration of the pass.
    unsafe { CStr::from_ptr(text).to_bytes() }
}

fn trim_base(text: &[u8]) -> &[u8] {
    let first = text
        .iter()
        .position(|&b| !matches!(b, b' ' | b'\t' | b'\n'));
    first.map_or(b"", |i| &text[i..])
}

fn strip_heritage<'a>(text: &'a [u8], keyword: &[u8]) -> &'a [u8] {
    text.strip_prefix(keyword)
        .filter(|tail| matches!(tail.first(), Some(b' ' | b'\t')))
        .unwrap_or(text)
}

impl Population<'_> {
    unsafe fn base(
        &self,
        text: *const c_char,
        module: *const c_char,
    ) -> *const c_char {
        // SAFETY: The definition lends a heritage string and the module name.
        unsafe {
            let text = strip_heritage(trim_base(bytes(text)), b"extends");
            let text = trim_base(strip_heritage(text, b"implements"));
            let len = text
                .iter()
                .take_while(|&&b| {
                    !matches!(b, b' ' | b',' | b'<' | b'(' | b'\n' | b'\t')
                })
                .count();
            if len == 0 {
                return null();
            }
            let base = cbm_arena_strndup(self.arena, text.as_ptr().cast(), len);
            if base.is_null() || text[..len].contains(&b'.') {
                base
            } else {
                (self.ops.qualify)(self.arena, module, base)
            }
        }
    }

    unsafe fn file(&self, def: FileDefinition, module: *const c_char) {
        // SAFETY: All definition strings and registry rows belong to the native caller.
        unsafe {
            let symbol = def.symbol;
            match symbol.label() {
                b"Class" | b"Interface" => {
                    let count = terminated(def.bases).count();
                    let bases = terminated(def.bases)
                        .map(|text| self.base(text, module));
                    let row = TypeRow {
                        qn: symbol.qn,
                        name: symbol.name,
                        embedded: array(self.arena, bases, count),
                        fields: null(),
                        field_types: null(),
                        interface: symbol.label() == b"Interface",
                    };
                    mark_written(slice::from_ref(&row));
                    (self.ops.add_type)(self.registry, &row);
                }
                b"Function" | b"Method" => {
                    let returns = if !bytes(def.raw_return).is_empty() {
                        array(
                            self.arena,
                            std::iter::once_with(|| {
                                (self.ops.parse)(
                                    self.arena,
                                    def.raw_return,
                                    module,
                                )
                            }),
                            1,
                        )
                    } else {
                        let count = terminated(def.returns).count();
                        let returns = terminated(def.returns).map(|text| {
                            (self.ops.parse)(self.arena, text, module)
                        });
                        array(self.arena, returns, count)
                    };
                    let (names, params) = if !def.ordered_params.is_null()
                        || def.ordered_count > 0
                    {
                        (
                            null(),
                            (self.ops.ordered)(
                                self.arena,
                                def.ordered_params,
                                def.ordered_count,
                                module,
                            ),
                        )
                    } else {
                        let count = terminated(def.param_types).count();
                        let params = terminated(def.param_types).map(|text| {
                            (self.ops.parse)(self.arena, text, module)
                        });
                        (def.param_names, array(self.arena, params, count))
                    };
                    let signature =
                        cbm_type_func(self.arena.cast(), names, params, returns);
                    let mut receiver = null_mut();
                    if symbol.label() == b"Method"
                        && let Some(dot) = bytes(symbol.qn)
                            .iter()
                            .rposition(|&b| b == b'.')
                            .filter(|&i| i > 0)
                    {
                        receiver = cbm_arena_strndup(self.arena, symbol.qn, dot);
                        if !receiver.is_null()
                            && cbm_registry_lookup_type(self.registry, receiver)
                                .is_null()
                        {
                            let offset = bytes(receiver)
                                .iter()
                                .rposition(|&b| b == b'.')
                                .map_or(0, |dot| dot + 1);
                            let row = TypeRow {
                                qn: receiver,
                                name: receiver.add(offset),
                                embedded: null(),
                                fields: null(),
                                field_types: null(),
                                interface: false,
                            };
                            mark_written(slice::from_ref(&row));
                            (self.ops.add_type)(self.registry, &row);
                        }
                    }
                    (self.ops.add_func)(
                        self.registry,
                        symbol.qn,
                        symbol.name,
                        receiver,
                        signature,
                        -1,
                    );
                }
                _ => {}
            }
        }
    }

    unsafe fn fields(
        &self,
        text: &[u8],
        module: *const c_char,
    ) -> (Names, Types) {
        if text.is_empty() {
            return (null(), null());
        }
        // SAFETY: The arena owns the writable arrays and copies of each field.
        unsafe {
            let len = text.split(|&b| b == b'|').count() + 1;
            let names: *mut *const c_char = slots(self.arena, len);
            let types: *mut Type = slots(self.arena, len);
            if names.is_null() || types.is_null() {
                return (null(), null());
            }
            let mut count = 0;
            for text in text.split(|&b| b == b'|') {
                let field = cbm_arena_strndup(
                    self.arena,
                    text.as_ptr().cast(),
                    text.len(),
                );
                if !field.is_null()
                    && let Some(colon) = text.iter().position(|&b| b == b':')
                {
                    field.add(colon).write(0);
                    names.add(count).write(field);
                    types.add(count).write((self.ops.parse)(
                        self.arena,
                        field.add(colon + 1),
                        module,
                    ));
                    count += 1;
                }
            }
            (finish(names, count), finish(types, count))
        }
    }

    unsafe fn cross_methods(&self, text: &[u8], owner: *const c_char) {
        if text.is_empty() {
            return;
        }
        // SAFETY: The arena owns the method names and arrays, and the caller owns the registry.
        unsafe {
            let count = text.split(|&b| b == b'|').count();
            let names: *mut *const c_char = slots(self.arena, count + 1);
            let qns: *mut *const c_char = slots(self.arena, count + 1);
            if names.is_null() || qns.is_null() {
                return;
            }
            for (i, text) in text.split(|&b| b == b'|').enumerate() {
                let name = cbm_arena_strndup(
                    self.arena,
                    text.as_ptr().cast(),
                    text.len(),
                );
                names.add(i).write(name);
                qns.add(i)
                    .write((self.ops.qualify)(self.arena, owner, name));
            }
            let names = finish(names, count);
            let qns = finish(qns, count);
            let row = (self.ops.last_type)(self.registry);
            if !row.is_null() {
                (self.ops.set_methods)(row, names, qns);
            }
        }
    }

    unsafe fn cross(&self, def: CrossDefinition) {
        // SAFETY: Native definition strings and registry mutations are live for the pass.
        unsafe {
            let symbol = def.symbol;
            match symbol.label() {
                b"Class" | b"Interface" => {
                    let embedded = bytes(def.embedded);
                    let bases = embedded.split(|&b| b == b'|');
                    let count = if embedded.is_empty() {
                        0
                    } else {
                        bases.clone().count()
                    };
                    let bases = bases.map(|text| {
                        cbm_arena_strndup(
                            self.arena,
                            text.as_ptr().cast(),
                            text.len(),
                        )
                        .cast_const()
                    });
                    let embedded = array(self.arena, bases, count);
                    let (fields, field_types) =
                        self.fields(bytes(def.fields), def.module);
                    let row = TypeRow {
                        qn: symbol.qn,
                        name: symbol.name,
                        embedded,
                        fields,
                        field_types,
                        interface: symbol.label() == b"Interface",
                    };
                    mark_written(slice::from_ref(&row));
                    (self.ops.add_type)(self.registry, &row);
                    self.cross_methods(bytes(def.methods), symbol.qn);
                }
                b"Function" | b"Method" => {
                    let text = bytes(def.returns);
                    let parts = text.split(|&b| b == b'|');
                    let count = if text.is_empty() {
                        0
                    } else {
                        parts.clone().count()
                    };
                    let returns = parts.map(|part| {
                        let part = cbm_arena_strndup(
                            self.arena,
                            part.as_ptr().cast(),
                            part.len(),
                        );
                        (self.ops.parse)(self.arena, part, def.module)
                    });
                    let returns = array(self.arena, returns, count);
                    let params = (self.ops.ordered)(
                        self.arena,
                        def.ordered_params,
                        def.ordered_count,
                        def.module,
                    );
                    let signature = cbm_type_func(
                        self.arena.cast(),
                        null(),
                        params,
                        returns,
                    );
                    let receiver = if symbol.label() == b"Method" {
                        def.receiver
                    } else {
                        null()
                    };
                    (self.ops.add_func)(
                        self.registry,
                        symbol.qn,
                        symbol.name,
                        receiver,
                        signature,
                        -1,
                    );
                }
                _ => {}
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_register_file_defs(
    arena: *mut Arena,
    registry: *mut TypeRegistry,
    defs: *const c_void,
    count: c_int,
    module: *const c_char,
    ops: &Operations,
    definition: unsafe extern "C" fn(*const c_void, c_int) -> FileDefinition,
) {
    let population = Population {
        arena,
        registry,
        ops,
    };
    for i in 0..count {
        // SAFETY: The native caller lends count definition rows.
        unsafe { population.file(definition(defs, i), module) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_register_cross_defs(
    arena: *mut Arena,
    registry: *mut TypeRegistry,
    defs: *const c_void,
    count: c_int,
    selection: &CrossSelection,
    ops: &Operations,
    definition: unsafe extern "C" fn(*const c_void, c_int) -> CrossDefinition,
) {
    let population = Population {
        arena,
        registry,
        ops,
    };
    // SAFETY: The native caller lends the module string and count definition rows.
    unsafe {
        for i in 0..count {
            if (!selection.ts_only || (selection.in_ts_family)(defs, i))
                && (selection.module.is_null() || {
                    let candidate = (selection.module_of)(defs, i);
                    let candidate = if candidate.is_null() {
                        c"".as_ptr()
                    } else {
                        candidate
                    };
                    libc::strcmp(candidate, selection.module) == 0
                })
            {
                population.cross(definition(defs, i));
            }
        }
    }
}

#[repr(C)]
struct ProjectOps {
    registry_size: usize,
    initialize: unsafe extern "C" fn(*mut TypeRegistry, *mut Arena),
    seed: unsafe extern "C" fn(*mut TypeRegistry, *mut Arena),
    reset_budget: unsafe extern "C" fn(usize),
    populate:
        unsafe extern "C" fn(*mut Arena, *mut TypeRegistry, *mut c_void, c_int),
    finalize: unsafe extern "C" fn(*mut TypeRegistry),
    seal: unsafe extern "C" fn(*mut TypeRegistry),
}

unsafe extern "C" {
    static cbm_ts_project_registry_ops: ProjectOps;
}

/// Build a shared read-only TS/JS/TSX registry. The caller lends
/// the project arena and its definition rows.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_ts_build_cross_registry(
    arena: *mut Arena,
    defs: *mut c_void,
    count: c_int,
) -> *mut TypeRegistry {
    // SAFETY: The native table describes the size and operations of a
    // registry in the live project arena.
    unsafe {
        let ops = &cbm_ts_project_registry_ops;
        let registry: *mut TypeRegistry =
            cbm_arena_alloc(arena, ops.registry_size).cast();
        if registry.is_null() {
            return registry;
        }
        (ops.initialize)(registry, arena);
        (ops.seed)(registry, arena);
        (ops.reset_budget)((count.max(1) as usize).wrapping_mul(1024));
        (ops.populate)(arena, registry, defs, count);
        (ops.finalize)(registry);
        (ops.seal)(registry);
        registry
    }
}

#[repr(C)]
struct FunctionNames {
    name: *const c_char,
    qn: *const c_char,
    receiver: *const c_char,
}

#[repr(C)]
struct TypeName {
    row: *mut RegisteredType,
    qn: *const c_char,
}

#[repr(C)]
struct MethodRows {
    function: unsafe extern "C" fn(*const TypeRegistry, c_int) -> FunctionNames,
    type_name: unsafe extern "C" fn(*mut TypeRegistry, c_int) -> TypeName,
    next: unsafe extern "C" fn(
        *const TypeRegistry,
        *mut c_void,
        *mut Arena,
        Names,
        *const c_char,
        c_int,
    ) -> c_int,
    set_methods: unsafe extern "C" fn(*mut RegisteredType, Names, Names),
    count_probe: unsafe extern "C" fn(),
}

#[repr(C)]
struct ReceiverRows<'a> {
    registry: *const TypeRegistry,
    rows: *mut c_void,
    scratch: *mut Arena,
    receivers: Names,
    func_count: c_int,
    ops: &'a MethodRows,
}

impl ReceiverRows<'_> {
    unsafe fn next(&self, owner: *const c_char, row: c_int) -> c_int {
        // SAFETY: The registry rows, optional index, and owner stay live.
        unsafe {
            if !self.receivers.is_null() {
                return (self.ops.next)(
                    self.registry,
                    self.rows,
                    self.scratch,
                    self.receivers,
                    owner,
                    row,
                );
            }
            let owner = CStr::from_ptr(owner);
            for index in row + 1..self.func_count {
                (self.ops.count_probe)();
                let receiver =
                    (self.ops.function)(self.registry, index).receiver;
                if !receiver.is_null() && CStr::from_ptr(receiver) == owner {
                    return index;
                }
            }
            -1
        }
    }
}

/// # Safety
/// The test caller lends the registry and index storage, an owner string,
/// and the previous row for that owner or -1.
#[cfg(feature = "native-engine-test-seams")]
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_next_receiver(
    rows: &ReceiverRows<'_>,
    owner: *const c_char,
    row: c_int,
) -> c_int {
    // SAFETY: The native test lends the same inputs as the production scan.
    unsafe { rows.next(owner, row) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_attach_file_methods(
    arena: *mut Arena,
    registry: *mut TypeRegistry,
    scratch: *mut Arena,
    rows: *mut c_void,
    func_count: c_int,
    type_count: c_int,
    ops: &MethodRows,
) {
    // SAFETY: The registry and scratch arena remain live, and the row callbacks accept these bounds.
    unsafe {
        let receivers: *mut *const c_char = if func_count > 0 {
            slots(scratch, func_count as usize)
        } else {
            null_mut()
        };
        if !receivers.is_null() {
            for i in 0..func_count {
                receivers
                    .add(i as usize)
                    .write((ops.function)(registry, i).receiver);
            }
            mark_written(slice::from_raw_parts(receivers, func_count as usize));
        }
        let receiver_rows = ReceiverRows {
            registry,
            rows,
            scratch,
            receivers,
            func_count,
            ops,
        };
        for i in 0..type_count {
            let owner = (ops.type_name)(registry, i);
            if owner.qn.is_null() {
                continue;
            }
            let next = |row| receiver_rows.next(owner.qn, row);
            let mut count = 0;
            let mut index = next(-1);
            while index >= 0 {
                count += 1;
                index = next(index);
            }
            if count == 0 {
                continue;
            }
            let names: *mut *const c_char = slots(arena, count + 1);
            let qns: *mut *const c_char = slots(arena, count + 1);
            if names.is_null() || qns.is_null() {
                continue;
            }
            let mut filled = 0;
            let mut index = next(-1);
            while index >= 0 && filled < count {
                let method = (ops.function)(registry, index);
                names.add(filled).write(method.name);
                qns.add(filled).write(method.qn);
                filled += 1;
                index = next(index);
            }
            (ops.set_methods)(
                owner.row,
                finish(names, filled),
                finish(qns, filled),
            );
        }
    }
}
