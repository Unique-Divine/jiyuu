//! Register the extracted types and signatures needed by the PHP LSP.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::go_eval::native::{Type, cbm_type_func};
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_arena_alloc, cbm_registry_lookup_type,
};
use crate::php_names::{cbm_arena_sprintf, dotted};
use crate::php_signature::{cbm_php_parse_return_type_text, cbm_php_split_pipe};

type Names = *const *const c_char;

#[repr(C)]
struct LocalDefinition {
    qn: *const c_char,
    name: *const c_char,
    label: *const c_char,
    receiver: *const c_char,
    bases: Names,
    legacy_params: Names,
    params: Names,
    param_count: c_int,
    return_type: *const c_char,
}

#[repr(C)]
struct CrossDefinition {
    qn: *const c_char,
    name: *const c_char,
    label: *const c_char,
    module: *const c_char,
    namespace: *const c_char,
    receiver: *const c_char,
    parents: *const c_char,
    methods: *const c_char,
    params: Names,
    returns: *const c_char,
    param_count: c_int,
    interface: bool,
}

unsafe extern "C" {
    fn cbm_php_local_definition_count(result: *const c_void) -> c_int;
    fn cbm_php_local_definition_view(
        result: *const c_void,
        index: c_int,
    ) -> LocalDefinition;
    fn cbm_php_cross_definition_view(
        defs: *const c_void,
        index: c_int,
    ) -> CrossDefinition;
    pub(crate) fn cbm_registry_finalize_into(
        reg: *mut TypeRegistry,
        index_arena: *mut Arena,
    );
    fn cbm_php_register_type_row(
        reg: *mut TypeRegistry,
        qn: *const c_char,
        name: *const c_char,
        interface: bool,
        parents: Names,
        methods: Names,
    );
    fn cbm_php_register_func_row(
        reg: *mut TypeRegistry,
        qn: *const c_char,
        name: *const c_char,
        receiver: *const c_char,
        signature: Type,
    );
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    pub(super) fn cbm_type_materialize_signature_params(
        arena: *mut Arena,
        texts: Names,
        count: c_int,
        parse: unsafe extern "C" fn(
            *mut Arena,
            *const c_char,
            *mut c_void,
        ) -> Type,
        ctx: *mut c_void,
    ) -> *const Type;
}

struct SignatureContext {
    module: *const c_char,
    namespace: *const c_char,
}

unsafe extern "C" fn signature_type(
    arena: *mut Arena,
    name: *const c_char,
    ctx: *mut c_void,
) -> Type {
    let ctx = unsafe { &*ctx.cast::<SignatureContext>() };
    unsafe {
        cbm_php_parse_return_type_text(
            arena,
            name,
            ctx.module,
            ctx.namespace,
            ptr::null(),
            ptr::null(),
            0,
        )
    }
}

/// # Safety
/// A non-null list of names is terminated by a null pointer.
unsafe fn name_count(names: Names) -> usize {
    let mut count = 0;
    if !names.is_null() {
        while !unsafe { *names.add(count) }.is_null() {
            count += 1;
        }
    }
    count
}

struct Registry {
    arena: *mut Arena,
    reg: *mut TypeRegistry,
}

impl Registry {
    fn allocate_types(&self, count: usize) -> *mut Type {
        unsafe { cbm_arena_alloc(self.arena, count * size_of::<Type>()) }.cast()
    }

    fn params(
        &self,
        texts: Names,
        count: c_int,
        mut ctx: SignatureContext,
    ) -> *const Type {
        unsafe {
            cbm_type_materialize_signature_params(
                self.arena,
                texts,
                count,
                signature_type,
                ptr::from_mut(&mut ctx).cast(),
            )
        }
    }

    fn local_parents(&self, names: Names, module: *const c_char) -> Names {
        let count = unsafe { name_count(names) };
        if count == 0 {
            return ptr::null();
        }
        let bytes = (count + 1) * size_of::<*const c_char>();
        let parents = unsafe { cbm_arena_alloc(self.arena, bytes) }
            .cast::<*const c_char>();
        if parents.is_null() {
            return ptr::null();
        }
        for i in 0..count {
            let raw = unsafe { *names.add(i) };
            let name = unsafe { CStr::from_ptr(raw) }.to_bytes();
            let parent = if let [b'\\', absolute @ ..] = name {
                unsafe { dotted(self.arena, absolute) }
            } else if name.contains(&b'.') {
                unsafe { dotted(self.arena, name) }
            } else {
                unsafe {
                    cbm_arena_sprintf(self.arena, c"%s.%s".as_ptr(), module, raw)
                }
            };
            unsafe { parents.add(i).write(parent) };
        }
        unsafe {
            parents.add(count).write(ptr::null());
            cbm_ffi_mark_written(parents.cast(), bytes);
        }
        parents
    }

    fn local_function(
        &self,
        def: LocalDefinition,
        method: bool,
        module: *const c_char,
    ) {
        let ctx = SignatureContext {
            module,
            namespace: ptr::null(),
        };
        let params = if !def.params.is_null() || def.param_count > 0 {
            self.params(def.params, def.param_count, ctx)
        } else if def.param_count == 0 && !def.legacy_params.is_null() {
            let count = unsafe { name_count(def.legacy_params) } as c_int;
            self.params(def.legacy_params, count, ctx)
        } else {
            ptr::null()
        };
        let result = unsafe {
            cbm_php_parse_return_type_text(
                self.arena,
                def.return_type,
                module,
                ptr::null(),
                ptr::null(),
                ptr::null(),
                0,
            )
        };
        let returns = self.allocate_types(2);
        if !returns.is_null() {
            unsafe {
                returns.write(result);
                returns.add(1).write(ptr::null());
                cbm_ffi_mark_written(returns.cast(), 2 * size_of::<Type>());
            }
        }
        let signature = unsafe {
            cbm_type_func(self.arena.cast(), ptr::null(), params, returns)
        };
        let receiver = if method { def.receiver } else { ptr::null() };
        unsafe {
            cbm_php_register_func_row(
                self.reg, def.qn, def.name, receiver, signature,
            )
        };
    }

    fn local(&self, def: LocalDefinition, module: *const c_char) {
        if def.qn.is_null() || def.name.is_null() || def.label.is_null() {
            return;
        }
        let label = unsafe { CStr::from_ptr(def.label) }.to_bytes();
        match label {
            b"Class" | b"Interface" | b"Trait" | b"Enum" | b"Type" => {
                let parents = self.local_parents(def.bases, module);
                unsafe {
                    cbm_php_register_type_row(
                        self.reg,
                        def.qn,
                        def.name,
                        label == b"Interface",
                        parents,
                        ptr::null(),
                    )
                };
            }
            b"Function" | b"Method" => {
                self.local_function(def, label == b"Method", module)
            }
            _ => {}
        }
    }

    fn cross_type(&self, def: CrossDefinition) {
        if def.qn.is_null() || def.name.is_null() || def.label.is_null() {
            return;
        }
        let label = unsafe { CStr::from_ptr(def.label) }.to_bytes();
        if !matches!(
            label,
            b"Class" | b"Interface" | b"Trait" | b"Enum" | b"Type"
        ) {
            return;
        }
        let parents = unsafe { cbm_php_split_pipe(self.arena, def.parents) };
        let methods = if !def.methods.is_null() && unsafe { *def.methods } != 0 {
            unsafe { cbm_php_split_pipe(self.arena, def.methods) }
        } else {
            ptr::null_mut()
        };
        unsafe {
            cbm_php_register_type_row(
                self.reg,
                def.qn,
                def.name,
                def.interface || label == b"Interface",
                parents,
                methods,
            )
        };
    }

    fn cross_returns(
        &self,
        text: *const c_char,
        module: *const c_char,
    ) -> *const Type {
        let spellings = unsafe { cbm_php_split_pipe(self.arena, text) };
        let count = unsafe { name_count(spellings) };
        if count == 0 {
            return ptr::null();
        }
        let returns = self.allocate_types(count + 1);
        if returns.is_null() {
            return ptr::null();
        }
        for i in 0..count {
            let ty = unsafe {
                cbm_php_parse_return_type_text(
                    self.arena,
                    *spellings.add(i),
                    module,
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    0,
                )
            };
            unsafe { returns.add(i).write(ty) };
        }
        unsafe {
            returns.add(count).write(ptr::null());
            cbm_ffi_mark_written(
                returns.cast(),
                (count + 1) * size_of::<Type>(),
            );
        }
        returns
    }

    fn register_receiver(&self, receiver: *const c_char) {
        if !unsafe { cbm_registry_lookup_type(self.reg, receiver) }.is_null() {
            return;
        }
        let name = unsafe { CStr::from_ptr(receiver) };
        let offset = name
            .to_bytes()
            .iter()
            .rposition(|&byte| byte == b'.')
            .map_or(0, |i| i + 1);
        unsafe {
            cbm_php_register_type_row(
                self.reg,
                receiver,
                receiver.add(offset),
                false,
                ptr::null(),
                ptr::null(),
            )
        };
    }

    fn cross_function(&self, def: CrossDefinition) {
        if def.qn.is_null() || def.name.is_null() || def.label.is_null() {
            return;
        }
        let label = unsafe { CStr::from_ptr(def.label) }.to_bytes();
        if !matches!(label, b"Function" | b"Method") {
            return;
        }
        let module = if def.module.is_null() {
            c"".as_ptr()
        } else {
            def.module
        };
        let ctx = SignatureContext {
            module,
            namespace: def.namespace,
        };
        let params = self.params(def.params, def.param_count, ctx);
        let returns = self.cross_returns(def.returns, module);
        let signature = unsafe {
            cbm_type_func(self.arena.cast(), ptr::null(), params, returns)
        };
        let receiver = if label == b"Method"
            && !def.receiver.is_null()
            && unsafe { *def.receiver } != 0
        {
            self.register_receiver(def.receiver);
            def.receiver
        } else {
            ptr::null()
        };
        unsafe {
            cbm_php_register_func_row(
                self.reg, def.qn, def.name, receiver, signature,
            )
        };
    }
}

/// # Safety
/// The caller lends the live arena, registry, extracted rows, and module name.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_register_local_defs_rust(
    arena: *mut Arena,
    reg: *mut TypeRegistry,
    result: *const c_void,
    module: *const c_char,
) {
    let count = unsafe { cbm_php_local_definition_count(result) };
    let pass = Registry { arena, reg };
    for i in 0..count {
        pass.local(unsafe { cbm_php_local_definition_view(result, i) }, module);
    }
}

/// # Safety
/// C lends the live arenas, registry, and the counted definition array.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_register_lsp_defs_rust(
    arena: *mut Arena,
    index_arena: *mut Arena,
    reg: *mut TypeRegistry,
    defs: *const c_void,
    count: c_int,
) {
    let pass = Registry { arena, reg };
    for i in 0..count {
        pass.cross_type(unsafe { cbm_php_cross_definition_view(defs, i) });
    }
    // Keep the two passes so method receiver probes use the type index.
    if !index_arena.is_null() {
        unsafe { cbm_registry_finalize_into(reg, index_arena) };
    }
    for i in 0..count {
        pass.cross_function(unsafe { cbm_php_cross_definition_view(defs, i) });
    }
}
