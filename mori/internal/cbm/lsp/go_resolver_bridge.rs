//! Marshal extractor state into the Go resolver and publish completed rows.

use std::ffi::{c_char, c_int, c_void};
use std::mem::MaybeUninit;
use std::ptr::{self, null, null_mut};

use crate::ffi_output;
use crate::go_cross::rows;
use crate::go_eval::native::{
    self as eval, Type, cbm_go_eval_copy_name, cbm_type_builtin, cbm_type_named,
    cbm_type_pointer, cbm_type_slice, cbm_type_unknown,
};
use crate::go_identity::{mori_go_init_qn, mori_go_receiver_type_name};
use crate::go_types_native::{self, Bytes, Kind};
use crate::native_calls::{CallArray, NativeCall};
use crate::native_parser::{
    RawParser, RawTree, ts_parser_delete, ts_parser_new, ts_parser_set_language,
    ts_tree_delete,
};
use crate::native_scope::cbm_scope_lookup_callable;
use crate::native_tree::RawNode;
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_arena_alloc, cbm_arena_strdup,
    cbm_registry_lookup_func,
};
use crate::resolver::ResolveStatus;

#[path = "go_bridge_ffi.rs"]
mod ffi;
#[path = "go_bridge_registry.rs"]
mod registry;

use ffi::*;
use registry::Mode;

#[derive(Clone, Copy)]
#[repr(C)]
enum Status {
    Complete,
    Cancelled,
    Failed,
    Unavailable,
}

impl From<ResolveStatus> for Status {
    fn from(status: ResolveStatus) -> Self {
        match status {
            ResolveStatus::Complete => Self::Complete,
            ResolveStatus::Cancelled => Self::Cancelled,
            ResolveStatus::Failed => Self::Failed,
        }
    }
}

// Both capacities and their alignment are checked against the C layouts.
type RegistryStorage = MaybeUninit<[usize; 64]>;
const IMPORT_INDEX_WORDS: usize = 8;

struct Imports {
    names: *mut *const c_char,
    qns: *mut *const c_char,
    count: c_int,
    index: [usize; IMPORT_INDEX_WORDS],
}

impl Imports {
    fn empty() -> Self {
        Self {
            names: null_mut(),
            qns: null_mut(),
            count: 0,
            index: [0; IMPORT_INDEX_WORDS],
        }
    }

    unsafe fn borrowed(names: Names, qns: Names, count: c_int) -> Self {
        // These arrays were supplied by the cross-file caller. Only read them.
        Self {
            names: names.cast_mut(),
            qns: qns.cast_mut(),
            count,
            ..Self::empty()
        }
    }

    unsafe fn add(
        &mut self,
        arena: *mut Arena,
        name: *const c_char,
        qn: *const c_char,
    ) {
        if name.is_null() || qn.is_null() {
            return;
        }
        // SAFETY: This is an owned table. The original arena strings and
        // capacity stay live when the table moves to a larger arena allocation.
        unsafe {
            let count = self.count as usize;
            if count.is_multiple_of(32) {
                let size = (count + 33) * size_of::<*const c_char>();
                let names = cbm_arena_alloc(arena, size).cast::<*const c_char>();
                let qns = cbm_arena_alloc(arena, size).cast::<*const c_char>();
                if names.is_null() || qns.is_null() {
                    return;
                }
                if count != 0 {
                    ptr::copy_nonoverlapping(self.names, names, count);
                    ffi_output::written(names, count);
                    ptr::copy_nonoverlapping(self.qns, qns, count);
                }
                self.names = names;
                self.qns = qns;
            }
            ffi_output::write(
                self.names.add(count),
                cbm_arena_strdup(arena, name),
            );
            self.qns.add(count).write(cbm_arena_strdup(arena, qn));
            self.count += 1;
        }
    }

    unsafe fn find(
        &mut self,
        arena: *mut Arena,
        name: *const c_char,
    ) -> *const c_char {
        if name.is_null() {
            return null();
        }
        // SAFETY: Both tables have count live slots. C indexes only the
        // initialized slots, in order, and stores the first index per name.
        unsafe {
            cbm_ffi_mark_written(
                self.index.as_ptr().cast(),
                size_of_val(&self.index),
            );
            let row = mori_go_bridge_find_import(
                self.index.as_mut_ptr(),
                arena,
                self.names,
                self.count,
                name,
            );
            if row < 0 {
                null()
            } else {
                *self.qns.add(row as usize)
            }
        }
    }
}

struct File {
    arena: *mut Arena,
    source: *const c_char,
    len: c_int,
    package: *const c_char,
    imports: Imports,
    scope: *mut Scope,
    caller: *const c_char,
    staged: *mut CallArray,
    cancelled: Cancel,
}

impl File {
    fn new(
        arena: *mut Arena,
        source: *const c_char,
        len: c_int,
        package: *const c_char,
    ) -> Self {
        Self {
            arena,
            source,
            len,
            package,
            imports: Imports::empty(),
            scope: null_mut(),
            caller: null(),
            staged: null_mut(),
            cancelled: null(),
        }
    }

    fn has_source(&self, root: RawNode) -> bool {
        !root.is_null()
            && !self.source.is_null()
            && self.len >= 0
            && !self.package.is_null()
    }

    fn source_bytes(&self) -> Bytes {
        Bytes {
            data: self.source.cast(),
            len: self.len as usize,
        }
    }

    unsafe fn parse_type(&mut self, node: RawNode) -> Type {
        if !self.has_source(node) {
            return unsafe { cbm_type_unknown() };
        }
        // SAFETY: The type node borrows the same live source tree as this file.
        unsafe {
            go_types_native::mori_go_parse_type(
                node,
                self.source_bytes(),
                self.package,
                ptr::from_mut(self).cast(),
                Some(go_type_import),
                null(),
                go_type_make,
            )
            .cast()
        }
    }

    unsafe fn run(
        &mut self,
        root: RawNode,
        path: *const c_char,
        reg: *const TypeRegistry,
        out: *mut CallArray,
    ) -> Status {
        static OPS: eval::Operations = eval::Operations {
            scope_lookup,
            import: eval_import,
            parse_type: eval_parse_type,
            push_scope,
            pop_scope,
            bind,
            bind_value,
            set_caller,
            scope_callable,
            clear_callable,
            emit,
            cancelled: eval_cancelled,
        };
        // SAFETY: The caller owns the arena and output. The walker borrows
        // the tree, registry and file state for this invocation only.
        unsafe {
            if eval_cancelled(ptr::from_mut(self).cast()) {
                return Status::Cancelled;
            }
            if !self.has_source(root) {
                return Status::Unavailable;
            }
            if self.scope.is_null() || out.is_null() {
                return Status::Failed;
            }
            let mut staged = *out;
            // Force the first append to detach from the published array.
            staged.cap = staged.count;
            self.staged = &mut staged;
            let input = eval::Input {
                root,
                source: self.source.cast(),
                source_len: self.len as usize,
                package: self.package,
                path,
                arena: self.arena.cast(),
                registry: reg.cast(),
                operations: &OPS,
                depth_limit: mori_go_bridge_depth() as usize,
                import_names: self.imports.names,
                import_values: self.imports.qns,
                import_count: self.imports.count as usize,
                context: ptr::from_mut(self).cast(),
            };
            let status = eval::mori_go_walk_file(&input);
            self.staged = null_mut();
            if status == ResolveStatus::Complete && staged.count != (*out).count
            {
                out.write(staged);
                cbm_ffi_mark_written(out.cast(), size_of::<CallArray>());
            }
            status.into()
        }
    }
}

unsafe extern "C" fn go_type_import(
    context: *mut c_void,
    alias: Bytes,
) -> *const c_char {
    // SAFETY: The span belongs to a live syntax node in the current file.
    unsafe {
        let file = &mut *context.cast::<File>();
        let name =
            cbm_go_eval_copy_name(file.arena.cast(), alias.data, alias.len);
        file.imports.find(file.arena, name)
    }
}

unsafe extern "C" fn go_type_make(
    context: *mut c_void,
    kind: Kind,
    package: Bytes,
    name: Bytes,
    children: *const *const c_void,
    count: usize,
    detail: c_int,
) -> *const c_void {
    // SAFETY: The type parser lends initialized child pointers and spelling
    // spans. The native constructors own their results in the file arena.
    unsafe {
        let file = &*context.cast::<File>();
        let arena = file.arena.cast();
        let children = children.cast::<Type>();
        let ty = match kind {
            Kind::Unknown => cbm_type_unknown(),
            Kind::Builtin => cbm_type_builtin(
                arena,
                cbm_go_eval_copy_name(arena, name.data, name.len),
            ),
            Kind::Named => {
                let size = package.len + name.len + 2;
                let qn = cbm_arena_alloc(file.arena, size).cast::<u8>();
                if qn.is_null() {
                    return cbm_type_unknown().cast();
                }
                ptr::copy_nonoverlapping(package.data, qn, package.len);
                qn.add(package.len).write(b'.');
                ptr::copy_nonoverlapping(
                    name.data,
                    qn.add(package.len + 1),
                    name.len,
                );
                qn.add(size - 1).write(0);
                cbm_ffi_mark_written(qn.cast(), size);
                cbm_type_named(arena, qn.cast())
            }
            Kind::Pointer => cbm_type_pointer(arena, *children),
            Kind::Slice => cbm_type_slice(arena, *children),
            Kind::Map => cbm_type_map(arena, *children, *children.add(1)),
            Kind::Channel => cbm_type_channel(arena, *children, detail),
            Kind::Function => {
                let params = detail as usize;
                if params > count {
                    return cbm_type_unknown().cast();
                }
                eval::cbm_go_eval_func(
                    arena,
                    children,
                    params,
                    children.add(params),
                    count - params,
                )
            }
            Kind::Interface | Kind::Struct => mori_go_bridge_plain_type(
                file.arena,
                matches!(kind, Kind::Interface),
            ),
            Kind::Tuple => {
                eval::cbm_go_eval_tuple(arena, children, count as c_int)
            }
            Kind::TypeParameter => cbm_type_type_param(
                arena,
                cbm_go_eval_copy_name(arena, name.data, name.len),
            ),
        };
        ty.cast()
    }
}

unsafe extern "C" fn scope_lookup(
    context: *mut c_void,
    name: *const c_char,
    out: *mut Type,
) -> bool {
    // SAFETY: The walker lends an initialized file and a writable output slot.
    unsafe {
        mori_go_bridge_scope_lookup((*context.cast::<File>()).scope, name, out)
    }
}

unsafe extern "C" fn eval_import(
    context: *mut c_void,
    name: *const c_char,
) -> *const c_char {
    // SAFETY: The walker borrows this file's import table.
    unsafe {
        let file = &mut *context.cast::<File>();
        file.imports.find(file.arena, name)
    }
}

unsafe extern "C" fn eval_parse_type(
    context: *mut c_void,
    node: *const RawNode,
) -> Type {
    // SAFETY: The walker lends a node in the same live tree.
    unsafe { (&mut *context.cast::<File>()).parse_type(*node) }
}

unsafe extern "C" fn push_scope(
    context: *mut c_void,
    parent: *mut *mut Scope,
) -> bool {
    // SAFETY: The walker lends a writable parent slot, and the arena owns the scopes.
    unsafe {
        let file = &mut *context.cast::<File>();
        let prior = file.scope;
        parent.write(prior);
        file.scope = cbm_scope_push(file.arena, prior);
        file.scope != prior
    }
}

unsafe extern "C" fn pop_scope(context: *mut c_void, parent: *mut Scope) {
    // SAFETY: The walker restores a parent scope from this same arena.
    unsafe { (*context.cast::<File>()).scope = parent };
}

unsafe extern "C" fn bind(
    context: *mut c_void,
    name: *const c_char,
    ty: Type,
) -> bool {
    // SAFETY: Both name and type outlive the current scope.
    unsafe { cbm_scope_bind_checked((*context.cast::<File>()).scope, name, ty) }
}

unsafe extern "C" fn bind_value(
    context: *mut c_void,
    name: *const c_char,
    ty: Type,
    callable: *const c_char,
) -> bool {
    // SAFETY: All binding values outlive the current scope.
    unsafe {
        cbm_scope_bind_callable_checked(
            (*context.cast::<File>()).scope,
            name,
            ty,
            callable,
        )
    }
}

unsafe extern "C" fn set_caller(context: *mut c_void, caller: *const c_char) {
    // SAFETY: The walker supplies the arena-owned caller or NULL.
    unsafe { (*context.cast::<File>()).caller = caller };
}

unsafe extern "C" fn scope_callable(
    context: *mut c_void,
    name: *const c_char,
) -> *const c_char {
    // SAFETY: The walker lends a live name and scope.
    unsafe {
        cbm_scope_lookup_callable((*context.cast::<File>()).scope.cast(), name)
    }
}

unsafe extern "C" fn clear_callable(context: *mut c_void, name: *const c_char) {
    // SAFETY: The scope is private to this file.
    unsafe {
        cbm_scope_update_callable((*context.cast::<File>()).scope, name, null())
    };
}

unsafe extern "C" fn emit(
    context: *mut c_void,
    row: *const eval::Output,
) -> bool {
    // SAFETY: The walker lends the row while the native array stages a copy.
    unsafe {
        let file = &*context.cast::<File>();
        if file.caller.is_null() {
            return true;
        }
        let row = &*row;
        let emitted = mori_go_bridge_push_call(
            file.staged,
            file.arena,
            &NativeCall {
                caller: file.caller,
                callee: row.target,
                strategy: row.strategy,
                confidence: row.confidence,
                reason: row.reason,
                kind: row.kind,
                site: row.site,
                signature: null(),
            },
        );
        if emitted {
            mori_go_bridge_walk_emitted();
        }
        emitted
    }
}

unsafe extern "C" fn eval_cancelled(context: *mut c_void) -> bool {
    // SAFETY: The caller lends the cancellation token for the full walk.
    unsafe {
        mori_go_bridge_walk_cancelled()
            || mori_go_bridge_cancelled((*context.cast::<File>()).cancelled)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_go_receiver_type_name(
    arena: *mut Arena,
    receiver: RawNode,
    source: *const c_char,
    len: c_int,
) -> *mut c_char {
    if source.is_null() || len < 0 || receiver.is_null() {
        return null_mut();
    }
    // SAFETY: The extractor pins the source and tree for the call.
    unsafe {
        mori_go_receiver_type_name(
            arena.cast(),
            &receiver,
            source.cast(),
            len as usize,
        )
        .cast_mut()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_go_init_qn(
    arena: *mut Arena,
    base: *const c_char,
    path: *const c_char,
    declaration: RawNode,
    source: *const c_char,
    len: c_int,
) -> *const c_char {
    if base.is_null()
        || path.is_null()
        || source.is_null()
        || len < 0
        || declaration.is_null()
    {
        return base;
    }
    // SAFETY: The extractor pins the source, tree, and names for the call.
    unsafe {
        mori_go_init_qn(
            arena.cast(),
            base,
            path,
            &declaration,
            source.cast(),
            len as usize,
        )
    }
}

unsafe fn file_parts(result: *mut FileResult) -> FileParts {
    let mut parts = MaybeUninit::uninit();
    // SAFETY: The caller provides a live result. C initializes all fields.
    unsafe {
        mori_go_bridge_file(result, parts.as_mut_ptr());
        parts.assume_init()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_run_go_lsp_status(
    arena: *mut Arena,
    result: *mut FileResult,
    source: *const c_char,
    len: c_int,
    root: RawNode,
    path: *const c_char,
    cancelled: Cancel,
) -> Status {
    // SAFETY: The extractor lends its live result, tree, and cancellation token.
    unsafe {
        if mori_go_bridge_cancelled(cancelled) {
            return Status::Cancelled;
        }
        if arena.is_null()
            || result.is_null()
            || source.is_null()
            || len < 0
            || root.is_null()
        {
            return Status::Unavailable;
        }
        let parts = file_parts(result);
        let mut storage = RegistryStorage::uninit();
        let reg = storage.as_mut_ptr().cast::<TypeRegistry>();
        registry::init_file_registry(reg, arena);
        let mut file = File::new(arena, source, len, parts.module);
        registry::build(
            &mut file,
            reg,
            root,
            parts.defs,
            parts.def_count,
            Mode::Local,
        );
        registry::refine_generics(&mut file, reg, root);

        let mut walk = File::new(arena, source, len, parts.module);
        walk.scope = cbm_scope_push(arena, null_mut());
        walk.cancelled = cancelled;
        for row in 0..parts.import_count {
            let (mut name, mut qn) = (null(), null());
            mori_go_bridge_import(result, row, &mut name, &mut qn);
            walk.imports.add(arena, name, qn);
        }
        let status = walk.run(root, path, reg, parts.out);
        if matches!(status, Status::Failed) {
            mori_go_bridge_file_error(result);
        }
        status
    }
}

struct Parsed {
    parser: *mut RawParser,
    tree: *mut RawTree,
}

impl Drop for Parsed {
    fn drop(&mut self) {
        if !self.parser.is_null() {
            // SAFETY: A non-null parser owns the tree returned by this parse.
            unsafe {
                if !self.tree.is_null() {
                    ts_tree_delete(self.tree);
                }
                ts_parser_delete(self.parser);
            }
        }
    }
}

unsafe extern "C" fn parse_progress(state: *mut ParseState) -> bool {
    // SAFETY: Tree-sitter passes back the cancellation token from the parse.
    unsafe { mori_go_bridge_cancelled((*state).payload) }
}

impl Parsed {
    unsafe fn cross_file(
        source: *const c_char,
        len: c_int,
        cached: *mut RawTree,
        cancelled: Cancel,
    ) -> Result<Self, Status> {
        // SAFETY: The caller lends a source span and optional cached tree.
        unsafe {
            if mori_go_bridge_cancelled(cancelled) {
                return Err(Status::Cancelled);
            }
            if source.is_null() || len <= 0 {
                return Err(Status::Unavailable);
            }
            if !cached.is_null() {
                return Ok(Self {
                    parser: null_mut(),
                    tree: cached,
                });
            }
            let mut parsed = Self {
                parser: ts_parser_new(),
                tree: null_mut(),
            };
            if parsed.parser.is_null()
                || !ts_parser_set_language(parsed.parser, tree_sitter_go())
            {
                return Err(Status::Failed);
            }
            let progress = if cancelled.is_null() {
                None
            } else {
                Some(
                    parse_progress
                        as unsafe extern "C" fn(*mut ParseState) -> bool,
                )
            };
            parsed.tree = mori_go_bridge_parse(
                parsed.parser,
                source,
                len as u32,
                cancelled,
                progress,
            );
            if mori_go_bridge_cancelled(cancelled) {
                return Err(Status::Cancelled);
            }
            if parsed.tree.is_null() {
                return Err(Status::Failed);
            }
            Ok(parsed)
        }
    }
}

unsafe fn walk_cross(
    mut file: File,
    root: RawNode,
    path: *const c_char,
    reg: *const TypeRegistry,
    imports: Imports,
    out: *mut CallArray,
    cancelled: Cancel,
) -> Status {
    // SAFETY: The importer lends two parallel lists of count live slots.
    unsafe {
        file.scope = cbm_scope_push(file.arena, null_mut());
        file.cancelled = cancelled;
        for row in 0..imports.count {
            let row = row as usize;
            file.imports.add(
                file.arena,
                *imports.names.add(row),
                *imports.qns.add(row),
            );
        }
        file.run(root, path, reg, out)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_run_go_lsp_cross_status(
    arena: *mut Arena,
    source: *const c_char,
    len: c_int,
    module: *const c_char,
    path: *const c_char,
    defs: *const c_void,
    def_count: c_int,
    names: Names,
    qns: Names,
    import_count: c_int,
    cached: *mut RawTree,
    out: *mut CallArray,
    cancelled: Cancel,
) -> Status {
    // SAFETY: The cross-file caller lends source, input rows, and output storage.
    unsafe {
        let parsed = match Parsed::cross_file(source, len, cached, cancelled) {
            Ok(parsed) => parsed,
            Err(status) => return status,
        };
        let root = ts_tree_root_node(parsed.tree);
        let mut storage = RegistryStorage::uninit();
        let reg = storage.as_mut_ptr().cast::<TypeRegistry>();
        registry::init_file_registry(reg, arena);
        let mut file = File::new(arena, source, len, module);
        file.imports = Imports::borrowed(names, qns, import_count);
        registry::build(&mut file, reg, root, defs, def_count, Mode::Filtered);
        registry::refine_generics(&mut file, reg, root);
        cbm_registry_finalize(reg);

        walk_cross(
            File::new(arena, source, len, module),
            root,
            path,
            reg,
            Imports::borrowed(names, qns, import_count),
            out,
            cancelled,
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_go_build_cross_registry(
    arena: *mut Arena,
    defs: *const c_void,
    def_count: c_int,
) -> *mut TypeRegistry {
    if arena.is_null() {
        return null_mut();
    }
    // SAFETY: The project arena retains the sealed registry for all workers.
    unsafe {
        let reg = mori_go_bridge_project_alloc(arena);
        if reg.is_null() {
            return null_mut();
        }
        cbm_registry_init(reg, arena);
        cbm_go_stdlib_register(reg, arena);
        let mut file = File::new(arena, null(), 0, c"".as_ptr());
        registry::build(
            &mut file,
            reg,
            RawNode::NULL,
            defs,
            def_count,
            Mode::Project,
        );
        cbm_registry_finalize(reg);
        mori_go_bridge_registry_seal(reg);
        reg
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_run_go_lsp_cross_with_registry_status(
    arena: *mut Arena,
    source: *const c_char,
    len: c_int,
    module: *const c_char,
    path: *const c_char,
    reg: *const TypeRegistry,
    names: Names,
    qns: Names,
    import_count: c_int,
    cached: *mut RawTree,
    out: *mut CallArray,
    cancelled: Cancel,
) -> Status {
    // SAFETY: The caller lends a sealed registry. Only per-file state mutates.
    unsafe {
        if mori_go_bridge_cancelled(cancelled) {
            return Status::Cancelled;
        }
        if reg.is_null() {
            return Status::Unavailable;
        }
        let parsed = match Parsed::cross_file(source, len, cached, cancelled) {
            Ok(parsed) => parsed,
            Err(status) => return status,
        };
        walk_cross(
            File::new(arena, source, len, module),
            ts_tree_root_node(parsed.tree),
            path,
            reg,
            Imports::borrowed(names, qns, import_count),
            out,
            cancelled,
        )
    }
}

struct Metadata {
    arena: *mut Arena,
    registry: *const TypeRegistry,
    cancelled: Cancel,
    staged: CallArray,
}

unsafe extern "C" fn metadata_lookup(
    context: *mut c_void,
    name: rows::Bytes,
) -> rows::NativeIdentity {
    // SAFETY: The key includes a trailing NUL, and the sealed registry lends
    // the callable's identity for the full pass.
    unsafe {
        let ctx = &*context.cast::<Metadata>();
        cbm_ffi_mark_written(name.data.cast(), name.len + 1);
        let function = cbm_registry_lookup_func(ctx.registry, name.data.cast());
        if function.is_null() {
            rows::NativeIdentity {
                qualified_name: null(),
                signature: null(),
            }
        } else {
            rows::NativeIdentity {
                qualified_name: mori_go_bridge_callable_name(function),
                signature: mori_go_bridge_callable_suffix(function),
            }
        }
    }
}

unsafe extern "C" fn metadata_cancelled(context: *mut c_void) -> bool {
    // SAFETY: The caller lends its token through both metadata passes.
    unsafe { mori_go_bridge_cancelled((*context.cast::<Metadata>()).cancelled) }
}

unsafe extern "C" fn metadata_stage(
    context: *mut c_void,
    row: *const rows::OutputRow,
) -> bool {
    // SAFETY: The resolver lends live string spans, which the result arena copies.
    unsafe {
        let ctx = &mut *context.cast::<Metadata>();
        let row = &*row;
        let copy = |text: &rows::Bytes| {
            cbm_go_eval_copy_name(ctx.arena.cast(), text.data, text.len)
        };
        let caller = copy(&row.caller);
        let callee = copy(&row.callee);
        let strategy = copy(&row.strategy);
        let signature = if row.signature.data.is_null() {
            null()
        } else {
            copy(&row.signature)
        };
        if caller.is_null()
            || callee.is_null()
            || strategy.is_null()
            || (!row.signature.data.is_null() && signature.is_null())
        {
            return false;
        }
        mori_go_bridge_push_call(
            &mut ctx.staged,
            ctx.arena,
            &NativeCall {
                caller,
                callee,
                strategy,
                signature,
                confidence: row.confidence,
                reason: null(),
                kind: row.kind,
                site: row.site,
            },
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_go_stage_cross_metadata(
    result: *mut FileResult,
    reg: *const TypeRegistry,
    names: Names,
    qns: Names,
    import_count: c_int,
    cancelled: Cancel,
    output: *mut CallArray,
) -> Status {
    if result.is_null()
        || reg.is_null()
        || output.is_null()
        || import_count < 0
        || (import_count != 0 && (names.is_null() || qns.is_null()))
    {
        return Status::Failed;
    }
    // SAFETY: The result owns the original array and new arena allocations.
    // Cap the staging view at its count so the first append detaches it.
    unsafe {
        let parts = file_parts(result);
        let original = *parts.out;
        if original.count < 0
            || (original.count != 0 && original.items.is_null())
        {
            return Status::Failed;
        }
        let mut context = Metadata {
            arena: parts.arena,
            registry: reg,
            cancelled,
            staged: CallArray {
                cap: original.count,
                ..original
            },
        };
        let status = rows::mori_go_resolve_metadata(
            original.items,
            original.count as usize,
            parts.module,
            names,
            qns,
            import_count as usize,
            ptr::from_mut(&mut context).cast(),
            metadata_lookup,
            metadata_cancelled,
            metadata_stage,
        );
        if status == ResolveStatus::Complete {
            let staged = if context.staged.count == original.count {
                original
            } else {
                context.staged
            };
            output.write(staged);
            cbm_ffi_mark_written(output.cast(), size_of::<CallArray>());
        }
        status.into()
    }
}
