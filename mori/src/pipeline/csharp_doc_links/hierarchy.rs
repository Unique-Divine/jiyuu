//! Build the resolved C# base lists and propagate open hierarchies.

use super::{
    dispatch::{Context, Lookup},
    entities::Entity,
    scope::files::File,
    units::Unit,
};
use crate::ffi_output;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::slice;

#[repr(C)]
struct Declaration {
    file: c_int,
    local: c_int,
}

#[repr(C)]
struct Declarations {
    rows: *const Declaration,
    count: c_int,
}

#[repr(C)]
struct BaseWork {
    index: *mut c_void,
    files: *const File,
    units: *const Unit,
    lookup: *const Lookup,
    memo: *mut c_void,
    allocate: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
}

#[repr(C)]
struct BaseApi {
    declarations: unsafe extern "C" fn(*const BaseWork, c_int) -> Declarations,
    written: unsafe extern "C" fn(
        *const BaseWork,
        *const Declaration,
    ) -> *const c_char,
    allocate: unsafe extern "C" fn(*const BaseWork, c_int, usize) -> *mut c_int,
}

struct Parents {
    bases: *const c_int,
    count: c_int,
    twin: c_int,
    open: bool,
}

impl Parents {
    fn ids(&self) -> impl Iterator<Item = usize> {
        // SAFETY: The index publishes its completed base list for each entity.
        let bases = unsafe { initialized_rows(self.bases, self.count) };
        bases
            .iter()
            .copied()
            .chain((self.twin >= 0).then_some(self.twin))
            .map(|id| id as usize)
    }
}

struct Openness {
    rows: *mut Entity,
}

impl Openness {
    fn parents(&self, id: c_int) -> Parents {
        // SAFETY: The build supplies the initialized entity table.
        let row = unsafe { &*self.rows.add(id as usize) };
        Parents {
            bases: row.bases,
            count: row.base_count,
            twin: row.twin,
            open: row.open,
        }
    }

    fn mark(&self, id: c_int) -> bool {
        // SAFETY: The build has exclusive access to the entity being marked.
        let row = unsafe { &mut *self.rows.add(id as usize) };
        let changed = !row.open_any;
        unsafe { ffi_output::write(&raw mut row.open_any, true) };
        changed
    }
}

unsafe fn initialized_rows<'a, T>(data: *const T, count: c_int) -> &'a [T] {
    if count == 0 {
        &[]
    } else {
        // SAFETY: The caller supplies an initialized C index table and its length.
        unsafe { slice::from_raw_parts(data, count as usize) }
    }
}

fn zeroes(count: usize) -> Option<Vec<c_int>> {
    let mut rows = Vec::new();
    rows.try_reserve_exact(count).ok()?;
    rows.resize(count, 0);
    Some(rows)
}

struct BaseLists<'a> {
    legacy: Option<&'a BaseApi>,
    work: &'a BaseWork,
    rows: *mut Entity,
}

impl BaseLists<'_> {
    fn declarations(&self, entity: c_int) -> &[Declaration] {
        let (rows, count) = if let Some(api) = self.legacy {
            let declarations = unsafe { (api.declarations)(self.work, entity) };
            (declarations.rows, declarations.count)
        } else {
            // SAFETY: The completed entity index owns the declaration rows.
            let row = unsafe { &*self.rows.add(entity as usize) };
            (row.declarations.cast_const().cast(), row.declaration_count)
        };
        unsafe { initialized_rows(rows, count) }
    }

    fn written(&self, declaration: &Declaration) -> &[u8] {
        let source = if let Some(api) = self.legacy {
            unsafe { (api.written)(self.work, declaration) }
        } else {
            // SAFETY: Each declaration names a live type in the file table.
            unsafe {
                let file = self.work.files.add(declaration.file as usize);
                (*(*file).types.add(declaration.local as usize)).bases
            }
        };
        if source.is_null() {
            &[]
        } else {
            // SAFETY: The declaration's base list is stored as a C string in the index.
            unsafe { CStr::from_ptr(source) }.to_bytes()
        }
    }

    fn allocate(&self, entity: c_int, count: usize) -> Option<*mut c_int> {
        let output = if let Some(api) = self.legacy {
            unsafe { (api.allocate)(self.work, entity, count) }
        } else {
            let bytes = count.checked_mul(size_of::<c_int>())?;
            let output =
                unsafe { (self.work.allocate)(self.work.index, bytes) }.cast();
            // SAFETY: The build owns the entity row and publishes its base storage.
            unsafe {
                let row = self.rows.add(entity as usize);
                ffi_output::write(&raw mut (*row).bases, output);
            }
            output
        };
        (!output.is_null()).then_some(output)
    }

    fn resolve(&self, declaration: &Declaration, name: &[u8]) -> c_int {
        let work = self.work;
        // SAFETY: The declaration points to a live type in its own file.
        let mut context = unsafe {
            let file = work.files.add(declaration.file as usize);
            let ty = &*(*file).types.add(declaration.local as usize);
            Context::at(
                work.index,
                file,
                work.units,
                declaration.file,
                ty.region,
                ty.outer,
            )
        };
        context.product = false;
        context.memo = work.memo;
        unsafe { &*work.lookup }.resolve_base(&context, name)
    }

    fn resolve_all(&self, entities: c_int) -> Option<()> {
        let mut listed = zeroes(entities as usize + 1)?;
        for entity in 0..entities {
            let declarations = self.declarations(entity);
            let written: usize = declarations
                .iter()
                .map(|decl| {
                    let list = self.written(decl);
                    usize::from(!list.is_empty())
                        + list.iter().filter(|&&byte| byte == b'|').count()
                })
                .sum();
            if written == 0 {
                continue;
            }
            let output = self.allocate(entity, written)?;
            let mut count = 0;
            let mut open = false;
            for declaration in declarations {
                let mut list = self.written(declaration);
                while !list.is_empty() {
                    let delimiter = list.iter().position(|&byte| byte == b'|');
                    let len = delimiter.unwrap_or(list.len());
                    let base = self.resolve(declaration, &list[..len]);
                    if base < 0 {
                        open = true;
                    } else if base != entity
                        && listed[base as usize] != entity + 1
                    {
                        listed[base as usize] = entity + 1;
                        // SAFETY: There is one reserved space for each written base.
                        unsafe { output.add(count).write(base) };
                        count += 1;
                    }
                    list = delimiter.map_or(&[], |at| &list[at + 1..]);
                }
            }
            unsafe { ffi_output::written(output, count) };
            // SAFETY: The base list is complete and this build owns the row.
            let row = unsafe { &mut *self.rows.add(entity as usize) };
            let open = row.open || open;
            unsafe {
                ffi_output::write(&raw mut row.base_count, count as c_int);
                ffi_output::write(&raw mut row.open, open);
            }
        }
        Some(())
    }
}

fn mark_derived_open(openness: &Openness, entities: c_int) -> Option<()> {
    let count = entities as usize;
    let mut first = zeroes(count + 2)?;
    let mut queue = Vec::new();
    queue.try_reserve_exact(count + 1).ok()?;
    let mut edges = 0usize;
    for entity in 0..entities {
        let parents = openness.parents(entity);
        for parent in parents.ids() {
            first[parent + 2] += 1;
            edges += 1;
        }
    }
    let mut derived = zeroes(edges + 1)?;

    // Count each parent's derived types, then fill contiguous lists by index.
    for i in 2..first.len() {
        first[i] += first[i - 1];
    }
    for entity in 0..entities {
        let parents = openness.parents(entity);
        for parent in parents.ids() {
            let after = &mut first[parent + 1];
            derived[*after as usize] = entity;
            *after += 1;
        }
        if parents.open {
            openness.mark(entity);
            queue.push(entity);
        }
    }

    let mut head = 0;
    while let Some(&entity) = queue.get(head) {
        head += 1;
        let entity = entity as usize;
        for &child in
            &derived[first[entity] as usize..first[entity + 1] as usize]
        {
            if openness.mark(child) {
                queue.push(child);
            }
        }
    }
    Some(())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_resolve_bases(
    legacy: *const BaseApi,
    work: *const BaseWork,
    rows: *mut Entity,
    entities: c_int,
) -> bool {
    // SAFETY: The callbacks access the live index and using memo for this build.
    let (legacy, work) = unsafe { (legacy.as_ref(), &*work) };
    BaseLists { legacy, work, rows }
        .resolve_all(entities)
        .is_some()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_spread_open(
    rows: *mut Entity,
    entities: c_int,
) -> bool {
    // SAFETY: The caller provides all base lists and mutable openness flags.
    mark_derived_open(&Openness { rows }, entities).is_some()
}
