//! C storage operations used by the Go resolver bridge.

pub(super) use crate::native_type_registry::cbm_registry_finalize;

use std::ffi::{c_char, c_int, c_void};

use crate::go_cross::rows::NativeCall;
use crate::go_eval::native::Type;
use crate::go_registry_defs::Definition;
use crate::native_parser::{RawLanguage, RawParser, RawTree};
use crate::native_tree::RawNode;
use crate::native_type_registry::{Arena, RegisteredFunc, TypeRegistry};

pub(super) type Names = *const *const c_char;
pub(super) type Types = *const Type;
pub(super) type Cancel = *const c_int;
pub(super) type Scope = c_void;

#[repr(C)]
pub(super) struct FileResult {
    _opaque: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Calls {
    pub items: *const NativeCall,
    pub count: c_int,
    pub cap: c_int,
}

#[repr(C)]
pub(super) struct FileParts {
    pub arena: *mut Arena,
    pub module: *const c_char,
    pub defs: *const c_void,
    pub def_count: c_int,
    pub import_count: c_int,
    pub out: *mut Calls,
}

#[repr(C)]
pub(super) struct ParseState {
    pub payload: Cancel,
    offset: u32,
    has_error: bool,
}

unsafe extern "C" {
    pub(super) fn cbm_arena_strdup(
        arena: *mut Arena,
        name: *const c_char,
    ) -> *mut c_char;
    pub(super) fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    pub(super) fn cbm_registry_init(reg: *mut TypeRegistry, arena: *mut Arena);
    pub(super) fn cbm_go_stdlib_register(
        reg: *mut TypeRegistry,
        arena: *mut Arena,
    );

    pub(super) fn cbm_type_map(
        arena: *mut c_void,
        key: Type,
        value: Type,
    ) -> Type;
    pub(super) fn cbm_type_channel(
        arena: *mut c_void,
        item: Type,
        direction: c_int,
    ) -> Type;
    pub(super) fn cbm_type_type_param(
        arena: *mut c_void,
        name: *const c_char,
    ) -> Type;
    pub(super) fn cbm_type_func(
        arena: *mut c_void,
        names: Names,
        params: Types,
        returns: Types,
    ) -> Type;

    pub(super) fn cbm_scope_push(
        arena: *mut Arena,
        scope: *mut Scope,
    ) -> *mut Scope;
    pub(super) fn cbm_scope_bind_checked(
        scope: *mut Scope,
        name: *const c_char,
        ty: Type,
    ) -> bool;
    pub(super) fn cbm_scope_bind_callable_checked(
        scope: *mut Scope,
        name: *const c_char,
        ty: Type,
        callable: *const c_char,
    ) -> bool;
    pub(super) fn cbm_scope_lookup_callable(
        scope: *const Scope,
        name: *const c_char,
    ) -> *const c_char;
    pub(super) fn cbm_scope_update_callable(
        scope: *mut Scope,
        name: *const c_char,
        callable: *const c_char,
    ) -> bool;

    pub(super) fn tree_sitter_go() -> *const RawLanguage;
    pub(super) fn ts_tree_root_node(tree: *const RawTree) -> RawNode;
    pub(super) fn mori_go_bridge_parse(
        parser: *mut RawParser,
        source: *const c_char,
        len: u32,
        cancelled: Cancel,
        progress: Option<unsafe extern "C" fn(*mut ParseState) -> bool>,
    ) -> *mut RawTree;

    pub(super) fn mori_go_bridge_read_definition(
        defs: *const c_void,
        mode: u32,
        index: usize,
        out: *mut Definition,
    ) -> bool;
    pub(super) fn mori_go_bridge_stdlib_new(
        arena: *mut *mut Arena,
    ) -> *mut TypeRegistry;
    pub(super) fn mori_go_bridge_stdlib_free(reg: *mut TypeRegistry);
    pub(super) fn mori_go_bridge_project_alloc(
        arena: *mut Arena,
    ) -> *mut TypeRegistry;
    pub(super) fn mori_go_bridge_registry_fallback(
        reg: *mut TypeRegistry,
        base: *const TypeRegistry,
    );
    pub(super) fn mori_go_bridge_get_fallback(
        reg: *const TypeRegistry,
    ) -> *const TypeRegistry;
    pub(super) fn mori_go_bridge_registry_seal(reg: *mut TypeRegistry);
    pub(super) fn mori_go_bridge_registry_count(
        reg: *const TypeRegistry,
        functions: bool,
    ) -> c_int;
    pub(super) fn mori_go_bridge_registry_name(
        reg: *const TypeRegistry,
        functions: bool,
        row: c_int,
    ) -> *const c_char;
    pub(super) fn mori_go_bridge_work();
    pub(super) fn mori_go_bridge_add_type(
        reg: *mut TypeRegistry,
        qn: *const c_char,
        name: *const c_char,
        alias: *const c_char,
        embeds: Names,
        methods: Names,
        interface: bool,
    ) -> c_int;
    pub(super) fn mori_go_bridge_set_alias(
        reg: *mut TypeRegistry,
        row: c_int,
        alias: *const c_char,
    );
    pub(super) fn mori_go_bridge_set_embeds(
        reg: *mut TypeRegistry,
        row: c_int,
        names: Names,
    );
    pub(super) fn mori_go_bridge_set_methods(
        reg: *mut TypeRegistry,
        row: c_int,
        names: Names,
    );
    pub(super) fn mori_go_bridge_set_fields(
        reg: *mut TypeRegistry,
        row: c_int,
        names: Names,
        types: Types,
    );
    pub(super) fn mori_go_bridge_add_function(
        reg: *mut TypeRegistry,
        qn: *const c_char,
        name: *const c_char,
        receiver: *const c_char,
        signature: Type,
    );
    pub(super) fn mori_go_bridge_signature(
        reg: *const TypeRegistry,
        row: c_int,
    ) -> Type;
    pub(super) fn mori_go_bridge_set_generics(
        reg: *mut TypeRegistry,
        row: c_int,
        names: Names,
    );
    pub(super) fn mori_go_bridge_set_signature(
        reg: *mut TypeRegistry,
        row: c_int,
        signature: Type,
    );
    pub(super) fn mori_go_bridge_callable_name(
        function: *const RegisteredFunc,
    ) -> *const c_char;
    pub(super) fn mori_go_bridge_callable_suffix(
        function: *const RegisteredFunc,
    ) -> *const c_char;
    pub(super) fn mori_go_bridge_plain_type(
        arena: *mut Arena,
        interface: bool,
    ) -> Type;
    pub(super) fn mori_go_bridge_find_import(
        rows: *mut usize,
        arena: *mut Arena,
        names: Names,
        count: c_int,
        name: *const c_char,
    ) -> c_int;
    pub(super) fn mori_go_bridge_scope_lookup(
        scope: *mut Scope,
        name: *const c_char,
        ty: *mut Type,
    ) -> bool;
    pub(super) fn mori_go_bridge_walk_cancelled() -> bool;
    pub(super) fn mori_go_bridge_walk_emitted();
    pub(super) fn mori_go_bridge_depth() -> c_int;
    pub(super) fn mori_go_bridge_cancelled(cancelled: Cancel) -> bool;
    pub(super) fn mori_go_bridge_push_call(
        out: *mut Calls,
        arena: *mut Arena,
        row: *const NativeCall,
    ) -> bool;
    pub(super) fn mori_go_bridge_file(
        result: *mut FileResult,
        file: *mut FileParts,
    );
    pub(super) fn mori_go_bridge_import(
        result: *const FileResult,
        row: c_int,
        name: *mut *const c_char,
        qn: *mut *const c_char,
    );
    pub(super) fn mori_go_bridge_file_error(result: *mut FileResult);
}
