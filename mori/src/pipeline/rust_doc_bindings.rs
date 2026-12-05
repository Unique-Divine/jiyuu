//! Build sorted Rust doc-link binding and associated-item tables.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::{mem, ptr, slice};

use crate::native_hash_table::{HashTable, cbm_ht_set};
use crate::native_type_registry::{Arena, cbm_arena_alloc};

use super::rust_doc_path::{EXTERNAL, Entity, GAP, ITEM, NONE};
use super::rust_doc_reference::ParsedPath;
use super::rust_doc_scope::{
    DeclRow, ImplRow, ImportRow, ItemRow, MemberRow, ModuleRow, RefRow,
    SourceFile,
};

const BIND_ITEM: c_int = 0;
const BIND_CHILD: c_int = 1;
const BIND_IMPORT: c_int = 2;
const BIND_MAYBE: c_int = 3;

type Name = *const c_char;

#[repr(C)]
pub(super) struct Binding {
    pub(super) module: c_int,
    pub(super) name: Name,
    pub(super) kind: c_int,
    pub(super) index: c_int,
    pub(super) seq: c_int,
    pub(super) vis: u8,
}

#[repr(C)]
pub(super) struct ItemImpl {
    pub(super) item: c_int,
    pub(super) impl_id: c_int,
}

#[repr(C)]
pub(super) struct Associated {
    pub(super) item: c_int,
    pub(super) name: Name,
    pub(super) impl_id: c_int,
    pub(super) member: c_int,
}

#[repr(C)]
pub(crate) struct Input {
    pub(super) arena: *mut Arena,
    pub(super) files: *const SourceFile,
    pub(super) modules: *mut ModuleRow,
    pub(super) module_count: c_int,
    pub(super) decls: *const DeclRow,
    pub(super) decl_count: c_int,
    pub(super) items: *mut ItemRow,
    pub(super) item_count: c_int,
    pub(super) members: *mut MemberRow,
    pub(super) impls: *mut ImplRow,
    pub(super) impl_count: c_int,
    pub(super) imports: *const ImportRow,
    pub(super) import_count: c_int,
    pub(super) maybes: *const RefRow,
    pub(super) maybe_names: *const Name,
    pub(super) maybe_count: c_int,
    pub(super) blanket: *mut HashTable,
}

#[repr(C)]
pub(crate) struct Bindings {
    pub(super) bindings: *mut Binding,
    pub(super) binding_count: c_int,
    pub(super) globs: *mut RefRow,
    pub(super) glob_count: c_int,
    pub(super) named: *mut RefRow,
    pub(super) named_count: c_int,
}

#[repr(C)]
pub(crate) struct AssociatedItems {
    pub(super) item_impls: *mut ItemImpl,
    pub(super) item_impl_count: c_int,
    pub(super) associated: *mut Associated,
    pub(super) associated_count: c_int,
}

fn alloc<T>(arena: *mut Arena, count: usize) -> *mut T {
    unsafe { cbm_arena_alloc(arena, (count * mem::size_of::<T>()).max(1)) }
        .cast()
}

unsafe fn rows<'a, T>(data: *const T, count: c_int) -> &'a [T] {
    if count == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(data, count as usize) }
    }
}

unsafe fn rows_mut<'a, T>(data: *mut T, count: c_int) -> &'a mut [T] {
    if count == 0 {
        &mut []
    } else {
        unsafe { slice::from_raw_parts_mut(data, count as usize) }
    }
}

unsafe fn cmp_names(left: Name, right: Name) -> std::cmp::Ordering {
    unsafe { CStr::from_ptr(left) }
        .to_bytes()
        .cmp(unsafe { CStr::from_ptr(right) }.to_bytes())
}

impl Bindings {
    fn push(
        &mut self,
        module: c_int,
        name: Name,
        kind: c_int,
        index: c_int,
        vis: u8,
    ) {
        let seq = self.binding_count;
        let binding = Binding {
            module,
            name,
            kind,
            index,
            seq,
            vis,
        };
        unsafe { self.bindings.add(seq as usize).write(binding) };
        self.binding_count += 1;
    }
}

fn sort_import_ranges(
    modules: &mut [ModuleRow],
    refs: &mut [RefRow],
    glob: bool,
) {
    refs.sort_unstable_by_key(|row| (row.module, row.seq));
    for (i, row) in refs.iter().enumerate() {
        let module = &mut modules[row.module as usize];
        let (first, count) = if glob {
            (&mut module.glob_first, &mut module.glob_count)
        } else {
            (&mut module.named_first, &mut module.named_count)
        };
        if *count == 0 {
            *first = i as c_int;
        }
        *count += 1;
    }
}

/// The mutable module and member rows are disjoint from the input item rows.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_build_bindings(
    input: &Input,
    out: &mut Bindings,
) -> bool {
    let items = unsafe { rows(input.items, input.item_count) };
    let impls = unsafe { rows(input.impls, input.impl_count) };
    for (first, count) in items
        .iter()
        .map(|row| (row.member_first, row.member_count))
        .chain(impls.iter().map(|row| (row.member_first, row.member_count)))
    {
        if count > 1 {
            let members =
                unsafe { rows_mut(input.members.add(first as usize), count) };
            members.sort_unstable_by(|x, y| {
                unsafe { cmp_names(x.name, y.name) }.then(x.seq.cmp(&y.seq))
            });
        }
    }
    let cap = items.len() * 5
        + input.decl_count as usize
        + input.module_count as usize
        + input.import_count as usize
        + input.maybe_count as usize;
    out.bindings = alloc(input.arena, cap);
    out.globs = alloc(input.arena, input.import_count as usize);
    out.named = alloc(input.arena, input.import_count as usize);
    if out.bindings.is_null() || out.globs.is_null() || out.named.is_null() {
        return false;
    }

    for (i, item) in items.iter().enumerate() {
        out.push(item.module, item.name, BIND_ITEM, i as c_int, item.vis);
        let file = unsafe { &*input.files.add(item.file as usize) };
        if item.macro_export && !file.roots_top {
            for &root in &file.roots[..file.nroots as usize] {
                if root != item.module {
                    out.push(root, item.name, BIND_ITEM, i as c_int, b'p');
                }
            }
        }
    }
    let modules = unsafe { rows_mut(input.modules, input.module_count) };
    for (i, module) in modules.iter().enumerate() {
        if module.parent >= 0 {
            out.push(
                module.parent,
                module.name,
                BIND_CHILD,
                i as c_int,
                module.vis,
            );
        }
    }
    for decl in unsafe { rows(input.decls, input.decl_count) } {
        out.push(decl.module, decl.name, BIND_CHILD, decl.child, decl.vis);
    }
    for (i, import) in unsafe { rows(input.imports, input.import_count) }
        .iter()
        .enumerate()
    {
        let index = i as c_int;
        let row = RefRow {
            module: import.module,
            seq: import.seq,
            index,
        };
        if import.kind == b'g' {
            unsafe { out.globs.add(out.glob_count as usize).write(row) };
            out.glob_count += 1;
        } else {
            unsafe { out.named.add(out.named_count as usize).write(row) };
            out.named_count += 1;
            out.push(
                import.module,
                import.local,
                BIND_IMPORT,
                index,
                import.vis,
            );
        }
    }
    let maybes = unsafe { rows(input.maybes, input.maybe_count) };
    let names = unsafe { rows(input.maybe_names, input.maybe_count) };
    for (i, (row, &name)) in maybes.iter().zip(names).enumerate() {
        out.push(row.module, name, BIND_MAYBE, i as c_int, b'p');
    }
    let bindings = unsafe { rows_mut(out.bindings, out.binding_count) };
    bindings.sort_unstable_by(|x, y| {
        x.module
            .cmp(&y.module)
            .then_with(|| unsafe { cmp_names(x.name, y.name) })
            .then(x.seq.cmp(&y.seq))
    });
    for (i, row) in bindings.iter().enumerate() {
        let module = &mut modules[row.module as usize];
        if module.bind_count == 0 {
            module.bind_first = i as c_int;
        }
        module.bind_count += 1;
    }
    sort_import_ranges(
        modules,
        unsafe { rows_mut(out.globs, out.glob_count) },
        true,
    );
    sort_import_ranges(
        modules,
        unsafe { rows_mut(out.named, out.named_count) },
        false,
    );
    true
}

type TypeLookup = unsafe extern "C" fn(
    *const c_void,
    c_int,
    *const Name,
    c_int,
    bool,
) -> Entity;

unsafe fn type_path(
    host: *const c_void,
    lookup: TypeLookup,
    module: c_int,
    text: Name,
) -> Entity {
    let text = unsafe { CStr::from_ptr(text) };
    let Some(path) = ParsedPath::parse(text) else {
        return Entity::new(GAP, 0);
    };
    let mut names = [ptr::null(); 16];
    for (slot, name) in names.iter_mut().zip(path.names()) {
        *slot = name;
    }
    unsafe { lookup(host, module, names.as_ptr(), path.count, path.global) }
}

pub(super) unsafe fn alias_end(
    items: *const ItemRow,
    mut item: Entity,
) -> Entity {
    for _ in 0..8 {
        let row = unsafe { &*items.add(item.id as usize) };
        if row.kind != b'A' {
            return item;
        }
        item = row.alias_ent;
        if item.kind != ITEM {
            return Entity::weak(if item.kind == EXTERNAL {
                EXTERNAL
            } else {
                GAP
            });
        }
    }
    Entity::weak(GAP)
}

/// The host resolves each alias or impl header against the tables as built so
/// far. Rust does not hold an exclusive row reference during a lookup.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_build_types(
    host: *const c_void,
    input: &Input,
    lookup: TypeLookup,
    out: &mut AssociatedItems,
) -> bool {
    for i in 0..input.item_count as usize {
        let row = unsafe { input.items.add(i) };
        let (module, alias) = unsafe { ((*row).module, (*row).alias) };
        if !alias.is_null() {
            let target = unsafe { type_path(host, lookup, module, alias) };
            unsafe { (*row).alias_ent = target };
        }
    }
    let mut member_count = 0;
    for i in 0..input.impl_count as usize {
        let row = unsafe { input.impls.add(i) };
        let (module, self_path, trait_path) =
            unsafe { ((*row).module, (*row).self_path, (*row).trait_path) };
        let mut self_entity = if self_path.is_null() {
            Entity::default()
        } else {
            unsafe { type_path(host, lookup, module, self_path) }
        };
        if self_entity.kind == ITEM {
            self_entity = unsafe { alias_end(input.items, self_entity) };
            self_entity.weak = false;
        }
        if self_entity.kind == ITEM {
            let kind =
                unsafe { (*input.items.add(self_entity.id as usize)).kind };
            if !matches!(kind, b'S' | b'E' | b'U' | b'R' | b'A') {
                self_entity = Entity::new(GAP, 0);
            }
        }
        unsafe { (*row).self_ent = self_entity };
        if !trait_path.is_null() {
            let mut trait_entity = Entity::new(GAP, 0);
            if unsafe { CStr::from_ptr(trait_path) } != c"?" {
                let target =
                    unsafe { type_path(host, lookup, module, trait_path) };
                if target.kind != NONE {
                    trait_entity = target;
                }
            }
            unsafe { (*row).trait_ent = trait_entity };
        }
        member_count += unsafe { (*row).member_count };
    }
    out.item_impls = alloc(input.arena, input.impl_count as usize);
    out.associated = alloc(input.arena, member_count as usize);
    if out.item_impls.is_null() || out.associated.is_null() {
        return false;
    }
    for (i, row) in unsafe { rows(input.impls, input.impl_count) }
        .iter()
        .enumerate()
    {
        let index = i as c_int;
        let item = row.self_ent.id;
        for member in row.member_first..row.member_first + row.member_count {
            let name = unsafe { (*input.members.add(member as usize)).name };
            if row.self_ent.kind == ITEM {
                let related = Associated {
                    item,
                    name,
                    impl_id: index,
                    member,
                };
                unsafe {
                    out.associated
                        .add(out.associated_count as usize)
                        .write(related)
                };
                out.associated_count += 1;
            } else if row.self_path.is_null() {
                unsafe {
                    cbm_ht_set(
                        input.blanket,
                        name,
                        ptr::without_provenance_mut(1),
                    )
                };
            }
        }
        if row.self_ent.kind == ITEM {
            unsafe {
                out.item_impls.add(out.item_impl_count as usize).write(
                    ItemImpl {
                        item,
                        impl_id: index,
                    },
                )
            };
            out.item_impl_count += 1;
        }
    }
    let item_impls = unsafe { rows_mut(out.item_impls, out.item_impl_count) };
    item_impls.sort_unstable_by_key(|row| (row.item, row.impl_id));
    let associated = unsafe { rows_mut(out.associated, out.associated_count) };
    associated.sort_unstable_by(|x, y| {
        x.item
            .cmp(&y.item)
            .then_with(|| unsafe { cmp_names(x.name, y.name) })
            .then(x.impl_id.cmp(&y.impl_id))
            .then(x.member.cmp(&y.member))
    });
    for (i, entry) in item_impls.iter().enumerate() {
        let row = unsafe { &mut *input.items.add(entry.item as usize) };
        if row.impl_count == 0 {
            row.impl_first = i as c_int;
        }
        row.impl_count += 1;
    }
    true
}
