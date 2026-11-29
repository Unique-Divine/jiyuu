//! Own the Rust intra-doc resolver's index for one pipeline run.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::{mem, ptr, slice};

use crate::native_graph_buffer::{Node, cbm_gbuf_find_by_qn};
use crate::native_hash_table::{
    HashTable, cbm_ht_create, cbm_ht_free, cbm_ht_get,
};
use crate::native_type_registry::{Arena, cbm_arena_alloc};

use super::rust_doc_bindings::{
    AssociatedItems, Bindings, Input as BindingInput, alias_end,
    mori_rust_doc_build_bindings, mori_rust_doc_build_types,
};
use super::rust_doc_cargo::{
    Attachment, CargoOps, DeclView, DepKind, DepView, FileView, ModuleView,
    Reach, mori_rust_doc_cargo_build,
};
use super::rust_doc_lines::{
    Event, Item as LineItem, LineInput, Module as LineModule, Span,
    mori_rust_doc_file_lines,
};
use super::rust_doc_lookup::{
    Dependency, FindInput, LookupIndex, Package, mori_rust_doc_collapse,
    mori_rust_doc_find, mori_rust_doc_find_extern, mori_rust_doc_is_primitive,
};
use super::rust_doc_path::{
    Candidates, EXTERNAL, Entity, Found, GAP, GraphNode, ITEM, LinkContext,
    LinkOps, MACRO, MEMBER, MODULE, NONE, TYPE, TargetFacts, VALUE,
    mori_rust_doc_choose, mori_rust_doc_imports,
};
use super::rust_doc_reference::{
    DocLink, FileLines, Ops as ReferenceOps, Query, mori_rust_doc_is_local,
    mori_rust_doc_is_unowned, mori_rust_doc_resolve_reference,
};
use super::rust_doc_scope::{
    Counts, ScopeTables, SourceFile, mori_rust_doc_scope_count,
    mori_rust_doc_scope_is_manifest, mori_rust_doc_scope_read,
    mori_rust_doc_source_scope,
};

const NOT_FOUND: c_int = -1;
const FILE_SOURCE: c_int = 1;
const FILE_MANIFEST: c_int = 2;
const IMPL: u8 = 4;
const MEM_OTHER: c_int = 0;
const EDGE: c_int = 0;
const UNRESOLVED: c_int = 1;
const LOCAL: c_int = 2;

type Name = *const c_char;

#[repr(C)]
pub(crate) struct InputFile {
    rel_path: Name,
    scope: Name,
    run_file: c_int,
}

#[repr(C)]
pub(crate) struct Outcome {
    kind: c_int,
    target: *const Node,
    exact: bool,
    reason: c_int,
    target_first: u32,
    target_last: u32,
}

unsafe extern "C" {
    fn mori_doclink_rs_arena_new() -> *mut Arena;
    fn mori_doclink_rs_arena_drop(arena: *mut Arena);
    fn mori_doclink_rs_is_test_file(path: Name) -> bool;
    fn mori_doclink_rs_module_qn(
        arena: *mut Arena,
        project: Name,
        path: Name,
    ) -> Name;
    fn mori_doclink_rs_log_index(
        sources: c_int,
        packages: c_int,
        crate_roots: c_int,
        orphans: c_int,
        modules: c_int,
        items: c_int,
        imports: c_int,
        gaps: c_int,
    );
    fn mori_doclink_rs_log_error(step: Name);
    fn cbm_alloc(class: c_int, bytes: usize) -> *mut c_void;
    fn cbm_calloc(class: c_int, bytes: usize) -> *mut c_void;
    fn cbm_free(class: c_int, ptr: *mut c_void);
    fn cbm_fqn_compute(
        arena: *mut Arena,
        project: Name,
        path: Name,
        symbol: Name,
    ) -> *mut c_char;
}

struct Index {
    project: Name,
    files: *mut SourceFile,
    file_count: c_int,
    source_count: c_int,
    run_to_file: *mut c_int,
    run_count: c_int,
    tables: ScopeTables,
    module_count: c_int,
    packages: *mut Package,
    package_count: c_int,
    attachments: *mut Attachment,
    bindings: Bindings,
    types: AssociatedItems,
    blanket: *mut HashTable,
    spans: *mut Span,
    test_lines: *mut u32,
    crate_roots: c_int,
    orphans: c_int,
    gaps: c_int,
}

unsafe fn rows<'a, T>(ptr: *const T, len: c_int) -> &'a [T] {
    if len == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(ptr, len as usize) }
    }
}

fn test_path(path: &CStr) -> bool {
    (unsafe { mori_doclink_rs_is_test_file(path.as_ptr()) })
        || path
            .to_bytes()
            .rsplitn(2, |&byte| byte == b'/')
            .nth(1)
            .is_some_and(|directories| {
                directories.split(|&byte| byte == b'/').any(|segment| {
                    matches!(
                        segment,
                        b"tests"
                            | b"test"
                            | b"benches"
                            | b"examples"
                            | b"fixtures"
                    )
                })
            })
}

impl Index {
    fn binding_input(&self) -> BindingInput {
        BindingInput {
            arena: self.tables.arena,
            files: self.files,
            modules: self.tables.modules,
            module_count: self.module_count,
            decls: self.tables.decls.rows,
            decl_count: self.tables.decls.len,
            items: self.tables.items.rows,
            item_count: self.tables.items.len,
            members: self.tables.members.rows,
            impls: self.tables.impls.rows,
            impl_count: self.tables.impls.len,
            imports: self.tables.imports.rows,
            import_count: self.tables.imports.len,
            maybes: self.tables.maybes.rows,
            maybe_names: self.tables.maybe_names,
            maybe_count: self.tables.maybes.len,
            blanket: self.blanket,
        }
    }

    fn lookup_index(&self) -> LookupIndex {
        LookupIndex {
            files: self.files,
            modules: self.tables.modules,
            decls: self.tables.decls.rows,
            attachments: self.attachments.cast(),
            items: self.tables.items.rows,
            members: self.tables.members.rows,
            impls: self.tables.impls.rows,
            item_impls: self.types.item_impls,
            associated: self.types.associated,
            associated_count: self.types.associated_count,
            imports: self.tables.imports.rows,
            globs: self.bindings.globs,
            named: self.bindings.named,
            bindings: self.bindings.bindings,
            macro_uses: self.tables.macro_uses.rows,
            macro_use_count: self.tables.macro_uses.len,
            macro_decls: self.tables.macro_decls.rows,
            macro_decl_count: self.tables.macro_decls.len,
            packages: self.packages,
        }
    }

    fn copy_bytes(&mut self, value: &[u8]) -> Name {
        let destination = self.tables.alloc::<u8>(value.len() + 1);
        if !destination.is_null() {
            unsafe {
                ptr::copy_nonoverlapping(
                    value.as_ptr(),
                    destination,
                    value.len(),
                );
                destination.add(value.len()).write(0);
            }
        }
        destination.cast()
    }

    fn allocate_rows<T>(&mut self, count: usize) -> *mut T {
        let ptr = self.tables.alloc::<T>(count);
        if !ptr.is_null() {
            unsafe {
                ptr.cast::<u8>()
                    .write_bytes(0, (count * mem::size_of::<T>()).max(1))
            };
        }
        ptr
    }

    fn source_metadata(
        &mut self,
        file: &mut SourceFile,
        input: &InputFile,
        counts: &mut Counts,
    ) {
        let arena = self.tables.arena;
        let probe = unsafe {
            cbm_fqn_compute(arena, self.project, input.rel_path, c"x".as_ptr())
        };
        let path = unsafe { CStr::from_ptr(input.rel_path) };
        file.kind = FILE_SOURCE;
        file.fresh = input.run_file >= 0;
        file.test_path = test_path(path);
        if !probe.is_null() {
            let probe = unsafe { CStr::from_ptr(probe) }.to_bytes();
            if let Some((_, prefix)) = probe.split_last() {
                file.item_prefix = self.copy_bytes(prefix);
            }
        }
        file.module_qn = unsafe {
            mori_doclink_rs_module_qn(arena, self.project, input.rel_path)
        };
        self.tables.oom |=
            file.item_prefix.is_null() || file.module_qn.is_null();
        let modules_before = counts.modules;
        unsafe {
            mori_rust_doc_scope_count(
                mori_rust_doc_source_scope(input.scope),
                counts,
            )
        };
        file.nmods = counts.modules - modules_before + 1;
        file.mod_base = self.module_count;
        self.module_count += file.nmods;
        self.source_count += 1;
    }

    fn allocate_tables(&mut self, counts: &Counts) {
        self.tables.modules = self.allocate_rows(self.module_count as usize);
        self.tables.decls.rows = self.allocate_rows(counts.decls as usize);
        self.tables.items.rows = self.allocate_rows(counts.items as usize);
        self.tables.members.rows = self.allocate_rows(counts.members as usize);
        self.tables.impls.rows = self.allocate_rows(counts.impls as usize);
        self.tables.imports.rows = self.allocate_rows(counts.imports as usize);
        self.tables.maybes.rows = self.allocate_rows(counts.maybes as usize);
        self.tables.maybe_names = self.allocate_rows(counts.maybes as usize);
        self.tables.macro_uses.rows =
            self.allocate_rows(counts.macro_uses as usize);
        self.tables.macro_decls.rows =
            self.allocate_rows(counts.macro_decls as usize);
        self.tables.scopes.rows =
            self.allocate_rows(counts.items as usize + counts.impls as usize);
        self.tables.locals.rows = self.allocate_rows(counts.locals as usize);
        self.tables.unowned.rows = self.allocate_rows(counts.unowned as usize);
        self.packages = self.allocate_rows(self.package_count as usize);
    }

    fn load(&mut self, input: &[InputFile]) {
        self.files = self.allocate_rows(input.len());
        if self.files.is_null() {
            return;
        }
        let mut counts = Counts::default();
        for (i, src) in input.iter().enumerate() {
            let file = unsafe { &mut *self.files.add(i) };
            file.rel_path = src.rel_path;
            file.root_pkg = NOT_FOUND;
            file.pkg = NOT_FOUND;
            if (0..self.run_count).contains(&src.run_file) {
                unsafe {
                    self.run_to_file
                        .add(src.run_file as usize)
                        .write(i as c_int)
                };
            }
            let rel = unsafe { CStr::from_ptr(src.rel_path) }.to_bytes();
            if rel.ends_with(b".rs") {
                self.source_metadata(file, src, &mut counts);
            } else if rel
                .rsplit(|&byte| byte == b'/')
                .next()
                .is_some_and(|name| name == b"Cargo.toml")
                && unsafe { mori_rust_doc_scope_is_manifest(src.scope) }
            {
                file.kind = FILE_MANIFEST;
                self.package_count += 1;
            }
        }
        self.allocate_tables(&counts);
        if self.tables.oom {
            return;
        }
        for (i, src) in input.iter().enumerate() {
            let file = unsafe { &mut *self.files.add(i) };
            if file.kind != FILE_SOURCE {
                continue;
            }
            for module_id in file.mod_base..file.mod_base + file.nmods {
                let module =
                    unsafe { &mut *self.tables.modules.add(module_id as usize) };
                module.file = i as c_int;
                module.parent = NOT_FOUND;
            }
            unsafe {
                mori_rust_doc_scope_read(
                    &mut self.tables,
                    file,
                    i as c_int,
                    mori_rust_doc_source_scope(src.scope),
                );
            }
        }
        if self.tables.macro_uses.len > 1 {
            let table = &mut self.tables.macro_uses;
            unsafe { slice::from_raw_parts_mut(table.rows, table.len as usize) }
                .sort_unstable_by(|a, b| {
                    a.module.cmp(&b.module).then_with(|| unsafe {
                        CStr::from_ptr(a.macro_name)
                            .cmp(CStr::from_ptr(b.macro_name))
                    })
                });
        }
        if self.tables.macro_decls.len > 1 {
            let table = &mut self.tables.macro_decls;
            unsafe { slice::from_raw_parts_mut(table.rows, table.len as usize) }
                .sort_unstable_by(|a, b| unsafe {
                    CStr::from_ptr(a.name)
                        .cmp(CStr::from_ptr(b.name))
                        .then_with(|| {
                            CStr::from_ptr(a.macro_name)
                                .cmp(CStr::from_ptr(b.macro_name))
                        })
                });
        }
    }

    fn cargo(&mut self, files: &[InputFile]) {
        let file_count = self.file_count;
        let module_count = self.module_count;
        let decl_count = self.tables.decls.len;
        let mut host = CargoHost { index: self, files };
        let orphans = unsafe {
            mori_rust_doc_cargo_build(
                ptr::from_mut(&mut host).cast(),
                &CARGO_OPS,
                file_count,
                module_count,
                decl_count,
            )
        };
        if orphans < 0 {
            self.tables.oom = true;
        } else {
            self.orphans = orphans;
        }
    }

    fn line_indexes(&mut self) {
        let mut span_capacity = 0;
        let mut event_capacity = 0;
        for file in unsafe { rows(self.files, self.file_count) } {
            if file.kind == FILE_SOURCE && file.fresh {
                let events = (file.nmods as usize - 1) * 2;
                span_capacity += events + 1;
                event_capacity = event_capacity.max(events);
            }
        }
        self.spans = self.tables.alloc(span_capacity);
        self.test_lines = self.tables.alloc(self.tables.items.len as usize);
        let events: *mut Event = self.tables.alloc(event_capacity);
        if self.spans.is_null() || self.test_lines.is_null() || events.is_null()
        {
            return;
        }
        let mut span_count = 0;
        let mut test_count = 0;
        let host = ptr::from_ref(self).cast();
        for i in 0..self.file_count as usize {
            let file = unsafe { &mut *self.files.add(i) };
            if file.kind != FILE_SOURCE || !file.fresh {
                continue;
            }
            let table = &self.tables;
            let input = LineInput {
                mod_base: file.mod_base,
                nmods: file.nmods,
                item_first: file.item_first,
                item_count: file.item_count,
                scopes: unsafe {
                    table.scopes.rows.add(file.scope_first as usize)
                },
                scope_count: file.scope_count,
                locals: unsafe {
                    table.locals.rows.add(file.local_first as usize)
                },
                local_count: file.local_count,
                unowned: unsafe {
                    table.unowned.rows.add(file.unowned_first as usize)
                },
                unowned_count: file.unowned_count,
            };
            file.span_first = span_count;
            file.test_first = test_count;
            let out = unsafe {
                mori_rust_doc_file_lines(
                    host,
                    &input,
                    line_module,
                    line_item,
                    events,
                    self.spans.add(span_count as usize),
                    self.test_lines.add(test_count as usize),
                )
            };
            file.span_count = out.spans;
            file.test_count = out.tests;
            span_count += out.spans;
            test_count += out.tests;
        }
    }

    fn only_strong(&self, candidates: &Candidates) -> Entity {
        let mut strong = Candidates::default();
        for &entity in candidates.entries().iter().filter(|entity| !entity.weak)
        {
            strong.add(entity);
        }
        unsafe { mori_rust_doc_collapse(&self.lookup_index(), &mut strong) };
        if candidates.overflow || strong.count > 1 {
            Entity::new(GAP, 0)
        } else {
            strong.entries().first().copied().unwrap_or_default()
        }
    }

    fn resolve_import(&mut self, id: c_int, pass: c_int, last: bool) -> bool {
        let import = unsafe { self.tables.imports.rows.add(id as usize) };
        if unsafe { (*import).state } == 1 {
            return true;
        }
        let mut found = Found::default();
        let view = self.lookup_index();
        let row = unsafe { &*import };
        let kind = row.kind;
        if row.count > 0 && row.kind == b'x' {
            unsafe {
                mori_rust_doc_find_extern(
                    &view,
                    row.module,
                    id,
                    *row.segments,
                    &mut found,
                )
            };
        } else if row.count > 0 {
            let query = FindInput {
                module: row.module,
                segments: row.segments,
                count: row.count,
                global: row.global,
                mask: if row.kind == b'b' {
                    TYPE | VALUE | MACRO
                } else {
                    TYPE
                },
                self_entity: Entity::default(),
                import: id,
            };
            if unsafe {
                mori_rust_doc_find(&view, &query, pass, false, &mut found)
            } {
                if !last {
                    return false;
                }
                found = Found::default();
            }
        }
        let mut weak = NONE;
        let mut strong = false;
        let mut resolved = [Entity::default(); 3];
        for (entity, set) in resolved.iter_mut().zip(&found.namespaces) {
            let this_weak = only_weak(set);
            *entity = self.only_strong(set);
            entity.via_import = false;
            strong |= entity.kind != NONE;
            if weak != GAP && this_weak != NONE {
                weak = this_weak;
            }
        }
        if found.ambiguous || (!strong && weak != EXTERNAL) {
            weak = GAP;
            self.gaps += 1;
        }
        let spread = found.ambiguous || !strong;
        if spread {
            resolved.fill(Entity::new(weak, 0));
        }
        unsafe {
            (*import).resolved = resolved;
            (*import).state = 1;
            (*import).done_pass = pass;
            (*import).spread = kind == b'b' && spread;
        }
        true
    }
}

fn only_weak(set: &Candidates) -> u8 {
    let mut kind = NONE;
    for entity in set.entries() {
        if entity.weak && kind != GAP {
            kind = entity.kind;
        }
    }
    kind
}

struct CargoHost<'a> {
    index: &'a mut Index,
    files: &'a [InputFile],
}

unsafe extern "C" fn cargo_file(host: *const c_void, id: c_int) -> FileView {
    let host = unsafe { &*host.cast::<CargoHost<'_>>() };
    let file = unsafe { &*host.index.files.add(id as usize) };
    FileView {
        path: file.rel_path,
        scope: host.files[id as usize].scope,
        kind: file.kind as u8,
        test_path: file.test_path,
        first_module: file.mod_base,
        module_count: file.nmods,
        first_decl: file.decl_first,
        decl_count: file.decl_count,
    }
}

unsafe extern "C" fn cargo_module(host: *const c_void, id: c_int) -> ModuleView {
    let host = unsafe { &*host.cast::<CargoHost<'_>>() };
    let row = unsafe { &*host.index.tables.modules.add(id as usize) };
    ModuleView {
        name: row.name,
        file: row.file,
        parent: row.parent,
        path_attr: row.path_attr,
        cfg_test: row.cfg_test,
    }
}

unsafe extern "C" fn cargo_decl(host: *const c_void, id: c_int) -> DeclView {
    let host = unsafe { &*host.cast::<CargoHost<'_>>() };
    let row = unsafe { &*host.index.tables.decls.rows.add(id as usize) };
    DeclView {
        name: row.name,
        path: row.path,
        module: row.module,
        cond_path: row.cond_path,
        cfg_test: row.cfg_test,
    }
}

unsafe extern "C" fn cargo_set_reach(
    host: *mut c_void,
    id: c_int,
    reach: Reach,
) {
    let index = &mut *unsafe { &mut *host.cast::<CargoHost<'_>>() }.index;
    let file = unsafe { &mut *index.files.add(id as usize) };
    file.root_pkg = reach.root_package;
    file.pkg = reach.package;
    file.roots = reach.roots;
    file.nroots = reach.count;
    file.roots_top = reach.overflow;
    file.in_lib = reach.in_lib;
    index.crate_roots += c_int::from(reach.root_package != NOT_FOUND);
}

unsafe extern "C" fn cargo_set_product(
    host: *mut c_void,
    id: c_int,
    product: bool,
) {
    let index = &mut *unsafe { &mut *host.cast::<CargoHost<'_>>() }.index;
    unsafe { (*index.tables.modules.add(id as usize)).product = product };
}

unsafe extern "C" fn cargo_set_attachments(
    host: *mut c_void,
    attachments: *const Attachment,
    count: usize,
) {
    if count == 0 {
        return;
    }
    let index = &mut *unsafe { &mut *host.cast::<CargoHost<'_>>() }.index;
    index.attachments = index.tables.alloc(count);
    if index.attachments.is_null() {
        return;
    }
    unsafe { ptr::copy_nonoverlapping(attachments, index.attachments, count) };
    for (i, attachment) in unsafe { slice::from_raw_parts(attachments, count) }
        .iter()
        .enumerate()
    {
        let decl = unsafe {
            &mut *index.tables.decls.rows.add(attachment.decl as usize)
        };
        decl.child = attachment.child;
        let module =
            unsafe { &mut *index.tables.modules.add(attachment.child as usize) };
        if module.attach_count == 0 {
            module.attach_first = i as c_int;
        }
        module.attach_count += 1;
    }
}

unsafe fn bytes<'a>(data: *const u8, len: usize) -> &'a [u8] {
    if len == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(data, len) }
    }
}

unsafe extern "C" fn cargo_set_package(
    host: *mut c_void,
    id: c_int,
    edition: c_int,
    broken: bool,
    lib_root: c_int,
    lib_name: *const u8,
    lib_len: usize,
    deps: *const DepView,
    count: usize,
) {
    let index = &mut *unsafe { &mut *host.cast::<CargoHost<'_>>() }.index;
    let pkg = unsafe { &mut *index.packages.add(id as usize) };
    pkg.edition = edition;
    pkg.broken = broken;
    pkg.lib_root = lib_root;
    pkg.lib_name = if lib_name.is_null() {
        ptr::null()
    } else {
        index.copy_bytes(unsafe { bytes(lib_name, lib_len) })
    };
    let dependencies = index.tables.alloc::<Dependency>(count);
    pkg.dependencies = dependencies;
    if dependencies.is_null() {
        return;
    }
    pkg.dependency_count = count as c_int;
    for (i, dep) in unsafe { rows(deps, count as c_int) }.iter().enumerate() {
        let name = index.copy_bytes(unsafe { bytes(dep.key, dep.key_len) });
        let target = match dep.kind {
            DepKind::Module => Entity::new(MODULE, dep.module),
            DepKind::External => Entity::new(EXTERNAL, 0),
            DepKind::Gap => Entity::new(GAP, 0),
        };
        unsafe { dependencies.add(i).write(Dependency { name, target }) };
    }
}

static CARGO_OPS: CargoOps = CargoOps {
    file: cargo_file,
    module: cargo_module,
    decl: cargo_decl,
    set_reach: cargo_set_reach,
    set_product: cargo_set_product,
    set_attachments: cargo_set_attachments,
    set_package: cargo_set_package,
};

unsafe extern "C" fn line_module(host: *const c_void, id: c_int) -> LineModule {
    let index = unsafe { &*host.cast::<Index>() };
    let m = unsafe { &*index.tables.modules.add(id as usize) };
    LineModule {
        parent: m.parent,
        start: m.start,
        end: m.end,
    }
}

unsafe extern "C" fn line_item(host: *const c_void, id: c_int) -> LineItem {
    let index = unsafe { &*host.cast::<Index>() };
    let item = unsafe { &*index.tables.items.rows.add(id as usize) };
    LineItem {
        start: item.start,
        test: item.test,
    }
}

unsafe extern "C" fn import_attempt(
    host: *mut c_void,
    id: c_int,
    pass: c_int,
    last: bool,
) -> bool {
    unsafe { &mut *host.cast::<Index>() }.resolve_import(id, pass, last)
}

unsafe extern "C" fn lookup_type(
    host: *const c_void,
    module: c_int,
    segments: *const Name,
    count: c_int,
    global: bool,
) -> Entity {
    let index = unsafe { &*host.cast::<Index>() };
    let req = FindInput {
        module,
        segments,
        count,
        global,
        mask: TYPE,
        self_entity: Entity::default(),
        import: NOT_FOUND,
    };
    let mut found = Found::default();
    unsafe {
        mori_rust_doc_find(&index.lookup_index(), &req, 0, false, &mut found)
    };
    if found.ambiguous {
        return Entity::new(GAP, 0);
    }
    let strong = index.only_strong(&found.namespaces[0]);
    let weak = only_weak(&found.namespaces[0]);
    if strong.kind == NONE && weak != NONE {
        Entity::new(weak, 0)
    } else {
        strong
    }
}

fn label(code: u8) -> Name {
    match code {
        b'S' => c"Struct",
        b'E' => c"Enum",
        b'C' => c"Class",
        b'I' => c"Interface",
        b'T' => c"Type",
        b'F' => c"Function",
        b'V' => c"Variable",
        b'M' => c"Method",
        b'D' => c"Field",
        _ => return ptr::null(),
    }
    .as_ptr()
}

fn derive_declares(derives: &CStr, name: &CStr) -> bool {
    let name = name.to_bytes();
    if name.len() >= 62 {
        return false;
    }
    derives
        .to_bytes()
        .split(|&byte| byte == b',')
        .any(|derive| {
            let methods: &[&[u8]] = match derive {
                b"Clone" => &[b"clone", b"clone_from"],
                b"Debug" => &[b"fmt"],
                b"Default" => &[b"default"],
                b"PartialEq" => &[b"eq", b"ne"],
                b"PartialOrd" => &[b"partial_cmp", b"lt", b"le", b"gt", b"ge"],
                b"Ord" => &[b"cmp", b"max", b"min", b"clamp"],
                b"Hash" => &[b"hash", b"hash_slice"],
                _ => return false,
            };
            methods.contains(&name)
        })
}

unsafe fn query<'a>(host: *const c_void) -> (&'a Query<'a>, &'a Index) {
    let q = unsafe { &*host.cast::<Query<'_>>() };
    (q, unsafe { &*q.index.cast::<Index>() })
}

unsafe extern "C" fn link_find(
    host: *const c_void,
    mask: c_int,
    out: &mut Found,
) {
    let (q, index) = unsafe { query(host) };
    let req = FindInput {
        module: q.module,
        segments: q.path.segments,
        count: q.path.count,
        global: q.path.global,
        mask,
        self_entity: q.self_entity,
        import: NOT_FOUND,
    };
    unsafe { mori_rust_doc_find(&index.lookup_index(), &req, 0, true, out) };
}

unsafe extern "C" fn link_collapse(host: *const c_void, out: &mut Candidates) {
    let (_, index) = unsafe { query(host) };
    unsafe { mori_rust_doc_collapse(&index.lookup_index(), out) };
}

unsafe extern "C" fn link_kind(host: *const c_void, entity: Entity) -> u8 {
    let (_, index) = unsafe { query(host) };
    match entity.kind {
        ITEM => unsafe {
            (*index.tables.items.rows.add(entity.id as usize)).kind
        },
        MEMBER => unsafe {
            (*index.tables.members.rows.add(entity.id as usize)).kind
        },
        _ => 0,
    }
}

unsafe extern "C" fn link_target(
    host: *const c_void,
    entity: Entity,
) -> TargetFacts {
    let (_, index) = unsafe { query(host) };
    let project =
        |file: c_int, module: c_int, suffix: Name, code: u8, test: bool| {
            let file = unsafe { &*index.files.add(file as usize) };
            let product =
                unsafe { (*index.tables.modules.add(module as usize)).product };
            TargetFacts {
                path: file.rel_path,
                prefix: file.item_prefix,
                suffix,
                label: label(code),
                product: product && !test,
                external: false,
            }
        };
    match entity.kind {
        ITEM => {
            let it =
                unsafe { &*index.tables.items.rows.add(entity.id as usize) };
            project(it.file, it.module, it.suffix, it.label, it.test)
        }
        MEMBER => {
            let member =
                unsafe { &*index.tables.members.rows.add(entity.id as usize) };
            project(
                member.file,
                member.module,
                member.suffix,
                member.label,
                member.owner_test,
            )
        }
        MODULE => {
            let module =
                unsafe { &*index.tables.modules.add(entity.id as usize) };
            let file = unsafe { &*index.files.add(module.file as usize) };
            TargetFacts {
                path: file.rel_path,
                prefix: ptr::null(),
                suffix: if module.parent < 0 {
                    file.module_qn
                } else {
                    ptr::null()
                },
                label: c"Module".as_ptr(),
                product: module.product,
                external: false,
            }
        }
        _ => TargetFacts {
            path: ptr::null(),
            prefix: ptr::null(),
            suffix: ptr::null(),
            label: ptr::null(),
            product: true,
            external: entity.kind == EXTERNAL
                || (entity.kind == IMPL
                    && unsafe {
                        (*index.tables.impls.rows.add(entity.id as usize))
                            .self_ent
                            .kind
                    } == EXTERNAL),
        },
    }
}

unsafe extern "C" fn link_by_qn(graph: *const c_void, qn: Name) -> GraphNode {
    let ptr = unsafe { cbm_gbuf_find_by_qn(graph, qn) };
    if let Some(node) = unsafe { ptr.as_ref() } {
        GraphNode {
            node: ptr.cast(),
            path: node.file_path,
            label: node.label,
        }
    } else {
        GraphNode {
            node: ptr::null(),
            path: ptr::null(),
            label: ptr::null(),
        }
    }
}

unsafe extern "C" fn link_hidden(
    host: *const c_void,
    item: c_int,
    name: Name,
) -> bool {
    let (_, index) = unsafe { query(host) };
    let end =
        unsafe { alias_end(index.tables.items.rows, Entity::new(ITEM, item)) };
    if end.kind != ITEM {
        return false;
    }
    let it = unsafe { &*index.tables.items.rows.add(end.id as usize) };
    if !matches!(it.kind, b'S' | b'E' | b'U') {
        return false;
    }
    (!it.derives.is_null()
        && unsafe {
            derive_declares(CStr::from_ptr(it.derives), CStr::from_ptr(name))
        })
        || it.impl_count > 256
        || !unsafe { cbm_ht_get(index.blanket, name) }.is_null()
}

unsafe extern "C" fn link_local(host: *const c_void, name: Name) -> bool {
    let (q, index) = unsafe { query(host) };
    let file = unsafe { &*q.file.cast::<SourceFile>() };
    !q.file_level
        && unsafe {
            mori_rust_doc_is_local(
                index.tables.locals.rows.add(file.local_first as usize),
                file.local_count,
                q.link.def_line,
                name,
            )
        }
}

unsafe extern "C" fn link_unowned(host: *const c_void) -> bool {
    let (q, index) = unsafe { query(host) };
    let file = unsafe { &*q.file.cast::<SourceFile>() };
    !q.file_level
        && unsafe {
            mori_rust_doc_is_unowned(
                index.tables.unowned.rows.add(file.unowned_first as usize),
                file.unowned_count,
                q.link.def_line,
                file.item_prefix,
                q.link.source_qn,
            )
        }
}

static LINK_OPS: LinkOps = LinkOps {
    find: link_find,
    collapse: link_collapse,
    entity_kind: link_kind,
    target: link_target,
    by_qn: link_by_qn,
    hidden: link_hidden,
    local: link_local,
    unowned: link_unowned,
};

unsafe extern "C" fn ref_impl_self(host: *const c_void, id: c_int) -> Entity {
    let index = unsafe { &*host.cast::<Index>() };
    unsafe { (*index.tables.impls.rows.add(id as usize)).self_ent }
}

unsafe extern "C" fn ref_product(
    host: *const c_void,
    module: c_int,
    entity: Entity,
) -> bool {
    let index = unsafe { &*host.cast::<Index>() };
    unsafe {
        (*index.tables.modules.add(module as usize)).product
            && (entity.kind != ITEM
                || !(*index.tables.items.rows.add(entity.id as usize)).test)
    }
}

unsafe extern "C" fn ref_decide(
    q: &Query<'_>,
    graph: *const c_void,
    out: *mut c_void,
) {
    let ctx = LinkContext {
        dis: q.disambiguator,
        single: q.single,
        product: q.product,
        first: unsafe { *q.path.segments },
        last: unsafe { *q.path.segments.add(q.path.count as usize - 1) },
    };
    let result = unsafe {
        mori_rust_doc_choose(
            ptr::from_ref(q).cast(),
            graph,
            &LINK_OPS,
            &ctx,
            q.single && mori_rust_doc_is_primitive(ctx.first),
        )
    };
    let out = out.cast::<Outcome>();
    unsafe {
        (*out).target = result.target.cast();
        (*out).exact = result.exact;
        (*out).reason = result.reason as c_int;
        if !result.target.is_null() {
            (*out).kind = EDGE;
        } else if result.local {
            (*out).kind = LOCAL;
        }
    }
}

static REFERENCE_OPS: ReferenceOps = ReferenceOps {
    impl_self: ref_impl_self,
    product: ref_product,
    decide: ref_decide,
};

/// Allocate and build one index. The file paths and scope strings stay live
/// until the host destroys the index, and only the call borrows the file list.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_index_build(
    project: Name,
    files: *const InputFile,
    file_count: c_int,
    run_count: c_int,
) -> *mut c_void {
    let raw = unsafe { cbm_calloc(MEM_OTHER, mem::size_of::<Index>()) }
        .cast::<Index>();
    let Some(index) = (unsafe { raw.as_mut() }) else {
        return ptr::null_mut();
    };
    index.project = project;
    index.file_count = file_count;
    index.run_count = run_count;
    index.tables.arena = unsafe { mori_doclink_rs_arena_new() };
    index.blanket = unsafe { cbm_ht_create(256) };
    index.run_to_file = unsafe {
        cbm_alloc(
            MEM_OTHER,
            run_count.max(1) as usize * mem::size_of::<c_int>(),
        )
    }
    .cast();
    if index.tables.arena.is_null()
        || index.blanket.is_null()
        || index.run_to_file.is_null()
    {
        unsafe {
            mori_doclink_rs_log_error(c"tables".as_ptr());
            mori_rust_doc_index_destroy(raw.cast());
        }
        return ptr::null_mut();
    }
    for i in 0..run_count as usize {
        unsafe { index.run_to_file.add(i).write(NOT_FOUND) };
    }
    let files = unsafe { rows(files, file_count) };
    index.load(files);
    if !index.tables.oom {
        index.cargo(files);
    }
    if !index.tables.oom {
        let input = index.binding_input();
        index.tables.oom = !unsafe {
            mori_rust_doc_build_bindings(&input, &mut index.bindings)
        };
    }
    if !index.tables.oom {
        unsafe {
            mori_rust_doc_imports(
                ptr::from_mut(index).cast(),
                index.tables.imports.len,
                import_attempt,
            )
        };
        let input = index.binding_input();
        let mut types = unsafe { mem::zeroed::<AssociatedItems>() };
        index.tables.oom = !unsafe {
            mori_rust_doc_build_types(
                ptr::from_ref(index).cast(),
                &input,
                lookup_type,
                &mut types,
            )
        };
        index.types = types;
        index.line_indexes();
    }
    if index.tables.oom {
        unsafe {
            mori_doclink_rs_log_error(c"index".as_ptr());
            mori_rust_doc_index_destroy(raw.cast());
        }
        return ptr::null_mut();
    }
    unsafe {
        mori_doclink_rs_log_index(
            index.source_count,
            index.package_count,
            index.crate_roots,
            index.orphans,
            index.module_count,
            index.tables.items.len,
            index.tables.imports.len,
            index.gaps,
        )
    };
    raw.cast()
}

/// Free one index returned by the builder. A null index is allowed.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_index_destroy(index: *mut c_void) {
    if let Some(index) = unsafe { index.cast::<Index>().as_ref() } {
        unsafe {
            cbm_ht_free(index.blanket);
            cbm_free(MEM_OTHER, index.run_to_file.cast());
            mori_doclink_rs_arena_drop(index.tables.arena);
        }
    }
    unsafe { cbm_free(MEM_OTHER, index) };
}

/// Resolve one reference with the immutable index and the run's graph.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_index_resolve(
    index: *const c_void,
    run_file: c_int,
    link: *const DocLink,
    graph: *const c_void,
    out: *mut Outcome,
) {
    unsafe {
        (*out).kind = UNRESOLVED;
        (*out).target = ptr::null();
        (*out).exact = false;
        (*out).reason = 0;
    }
    let (Some(index), Some(link)) =
        (unsafe { index.cast::<Index>().as_ref() }, unsafe {
            link.as_ref()
        })
    else {
        return;
    };
    if link.raw.is_null() || !(0..index.run_count).contains(&run_file) {
        return;
    }
    let id = unsafe { *index.run_to_file.add(run_file as usize) };
    if id < 0 {
        return;
    }
    let file = unsafe { &*index.files.add(id as usize) };
    if file.kind != FILE_SOURCE {
        return;
    }
    let lines = FileLines {
        file: ptr::from_ref(file).cast(),
        module: file.mod_base,
        err_line: file.err_line,
        spans: unsafe { index.spans.add(file.span_first as usize) },
        span_count: file.span_count,
        scopes: unsafe {
            index.tables.scopes.rows.add(file.scope_first as usize)
        },
        scope_count: file.scope_count,
        tests: unsafe { index.test_lines.add(file.test_first as usize) },
        test_count: file.test_count,
    };
    let reason = unsafe {
        mori_rust_doc_resolve_reference(
            ptr::from_ref(index).cast(),
            &lines,
            link,
            graph,
            &REFERENCE_OPS,
            out.cast(),
        )
    };
    if reason >= 0 {
        unsafe { (*out).reason = reason };
    }
}
