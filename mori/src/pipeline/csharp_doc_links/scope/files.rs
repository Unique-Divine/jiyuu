//! Publish each file's C# scope and assign it to a project or shared tree.

use super::rejected::{is_rejected_scope, quarantine_refused};
use super::transactions::Transaction;
use super::{
    Member, NONE, Reader, Region, Span, Tables, Type, TypeParameter, Using,
    read_scope,
};
use crate::ffi_output;
use crate::native_hash_table::{HashTable, cbm_ht_create, cbm_ht_free};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

#[repr(C)]
#[derive(Default)]
pub(in crate::csharp_doc_links) struct File {
    pub(in crate::csharp_doc_links) path: *const c_char,
    pub(in crate::csharp_doc_links) module: *const c_char,
    pub(in crate::csharp_doc_links) test: bool,
    stub: bool,
    pub(in crate::csharp_doc_links) unit: c_int,
    unplaced: *mut Span,
    unplaced_count: c_int,
    pub(in crate::csharp_doc_links) regions: *mut Region,
    pub(in crate::csharp_doc_links) region_count: c_int,
    pub(in crate::csharp_doc_links) usings: *mut Using,
    pub(in crate::csharp_doc_links) using_count: c_int,
    pub(in crate::csharp_doc_links) types: *mut Type,
    pub(in crate::csharp_doc_links) type_count: c_int,
    pub(in crate::csharp_doc_links) members: *mut Member,
    pub(in crate::csharp_doc_links) member_count: c_int,
    members_by_start: *mut c_int,
    type_parameters: *mut TypeParameter,
    type_parameter_count: c_int,
    pub(in crate::csharp_doc_links) rejected: bool,
}

#[repr(C)]
pub(in crate::csharp_doc_links) struct InputFile {
    pub(in crate::csharp_doc_links) path: *const c_char,
    pub(in crate::csharp_doc_links) scope: *const c_char,
    run_file: c_int,
}

#[repr(C)]
struct FileBuild {
    index: *mut c_void,
    inputs: *const InputFile,
    files: *mut File,
    count: c_int,
    run_to_file: *mut c_int,
    run_count: c_int,
    oom: *const bool,
    transaction: *const Transaction,
    rejected: *mut c_int,
}

#[repr(C)]
struct FileApi {
    module: unsafe extern "C" fn(*mut c_void, *const c_char) -> *const c_char,
    allocate: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
    unit: unsafe extern "C" fn(
        *mut c_void,
        *mut HashTable,
        *const c_char,
    ) -> c_int,
    stub: unsafe extern "C" fn(*mut c_void, c_int) -> bool,
}

unsafe extern "C" {
    pub(super) fn cbm_msb_is_project_scope(scope: *const c_char) -> bool;
    fn tolower(byte: c_int) -> c_int;
}

fn test_path(path: &CStr) -> bool {
    let bytes = path.to_bytes();
    let Some(last_slash) = bytes.iter().rposition(|&byte| byte == b'/') else {
        return false;
    };
    bytes[..last_slash]
        .split(|&byte| byte == b'/')
        .any(|directory| {
            let mut folded = [0; 256];
            if directory.len() >= folded.len() {
                return false;
            }
            for (output, &byte) in folded.iter_mut().zip(directory) {
                *output = unsafe { tolower(c_int::from(byte)) } as u8;
            }
            let directory = &folded[..directory.len()];
            matches!(directory, b"tests" | b"test")
                || [b".tests".as_slice(), b".unittests", b".functionaltests"]
                    .iter()
                    .any(|suffix| directory.ends_with(suffix))
        })
}

pub(super) struct ScopeRead<'a> {
    pub(super) index: *mut c_void,
    pub(super) transaction: &'a Transaction,
    pub(super) allocate: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
    pub(super) test: bool,
}

impl ScopeRead<'_> {
    pub(super) fn read(&mut self, scope: &CStr) -> Option<Tables> {
        let reader = Reader {
            work: (&raw mut *self).cast(),
            alloc: allocate_scope,
            declare_namespace: namespace,
            quarantine,
        };
        read_scope(&reader, scope)
    }
}

unsafe extern "C" fn allocate_scope(
    work: *mut c_void,
    bytes: usize,
) -> *mut c_void {
    let work = unsafe { &*work.cast::<ScopeRead<'_>>() };
    unsafe { (work.allocate)(work.index, bytes) }
}

unsafe extern "C" fn namespace(
    work: *mut c_void,
    parent: c_int,
    path: *const c_char,
) -> c_int {
    let work = unsafe { &*work.cast::<ScopeRead<'_>>() };
    let path = unsafe { CStr::from_ptr(path) };
    work.transaction
        .publish_namespace(parent, path, work.test)
        .unwrap_or(NONE)
}

unsafe extern "C" fn quarantine(work: *mut c_void, name: *const c_char) -> bool {
    let work = unsafe { &*work.cast::<ScopeRead<'_>>() };
    work.transaction.quarantine(name, work.test).is_some()
}

impl File {
    pub(in crate::csharp_doc_links) fn reference_tables(&self) -> Tables {
        Tables {
            regions: self.regions,
            region_count: self.region_count,
            usings: ptr::null_mut(),
            using_count: 0,
            types: self.types,
            type_count: self.type_count,
            members: self.members,
            member_count: self.member_count,
            unplaced: self.unplaced,
            unplaced_count: self.unplaced_count,
            type_parameters: ptr::null_mut(),
            type_parameter_count: 0,
            members_by_start: self.members_by_start,
        }
    }

    fn publish(&mut self, tables: Tables) {
        self.regions = tables.regions;
        self.region_count = tables.region_count;
        self.usings = tables.usings;
        self.using_count = tables.using_count;
        self.types = tables.types;
        self.type_count = tables.type_count;
        self.members = tables.members;
        self.member_count = tables.member_count;
        self.unplaced = tables.unplaced;
        self.unplaced_count = tables.unplaced_count;
        self.type_parameters = tables.type_parameters;
        self.type_parameter_count = tables.type_parameter_count;
        self.members_by_start = tables.members_by_start;
    }
}

impl FileBuild {
    fn file(
        &self,
        api: &FileApi,
        cache: *mut HashTable,
        id: c_int,
    ) -> *const c_char {
        // SAFETY: The index owns the native file array and publishes it once.
        let (input, file) = unsafe {
            (&*self.inputs.add(id as usize), self.files.add(id as usize))
        };
        let module = unsafe { (api.module)(self.index, input.path) };
        let test = test_path(unsafe { CStr::from_ptr(input.path) });
        let fresh = (0..self.run_count).contains(&input.run_file);
        unsafe {
            (*file).path = input.path;
            (*file).module = module;
            (*file).test = test;
        }
        let mut scope = if unsafe { cbm_msb_is_project_scope(input.scope) } {
            ptr::null()
        } else {
            input.scope
        };
        let marked = unsafe { is_rejected_scope(scope) };
        let transaction = unsafe { &*self.transaction };
        transaction.begin();
        let mut work = ScopeRead {
            index: self.index,
            transaction,
            allocate: api.allocate,
            test,
        };
        let taken = if scope.is_null() {
            true
        } else if marked {
            false
        } else if let Some(tables) = work.read(unsafe { CStr::from_ptr(scope) })
        {
            unsafe { (&mut *file).publish(tables) };
            true
        } else {
            false
        };
        if !taken {
            let oom = unsafe { *self.oom };
            if !marked && (oom || !fresh) {
                return if oom {
                    ffi_output::c_str(c"")
                } else {
                    input.path
                };
            }
            unsafe {
                transaction.rollback();
                file.write(File {
                    path: input.path,
                    module,
                    test,
                    rejected: true,
                    ..File::default()
                });
                ffi_output::written(file, 1);
                *self.rejected += 1;
            }
            if !unsafe {
                quarantine_refused(scope, (&raw mut work).cast(), quarantine)
            } {
                return ffi_output::c_str(c"");
            }
            scope = ptr::null();
        }

        if scope.is_null() {
            let region =
                unsafe { (api.allocate)(self.index, size_of::<Region>()) }
                    .cast::<Region>();
            unsafe {
                (*file).regions = region;
                (*file).region_count = 1;
                if !region.is_null() {
                    region.write(Region {
                        parent: NONE,
                        ..Region::default()
                    });
                    ffi_output::written(region, 1);
                }
            }
        }
        let unit = unsafe { (api.unit)(self.index, cache, input.path) };
        unsafe {
            (*file).unit = unit;
            (*file).stub = unit >= 0 && (api.stub)(self.index, unit);
            if fresh {
                self.run_to_file.add(input.run_file as usize).write(id);
            }
        }
        if module.is_null() || unsafe { *self.oom } {
            ffi_output::c_str(c"")
        } else {
            ptr::null()
        }
    }

    fn standard_namespaces(&self) {
        // SAFETY: Namespace parents precede their children, and root is row zero.
        unsafe {
            let table = &*(*self.transaction).table;
            let rows = *table.rows;
            for id in 1..*table.count as usize {
                let row = rows.add(id);
                let parent = (*row).parent as usize;
                (*row).standard = if parent == 0 {
                    CStr::from_ptr((*row).name) == c"System"
                } else {
                    (*rows.add(parent)).standard
                };
                ffi_output::written(&raw const (*row).standard, 1);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_build_files(
    input: *const FileBuild,
    api: *const FileApi,
) -> *const c_char {
    // SAFETY: The native build exclusive owns the input and writable file tables.
    let (input, api) = unsafe { (&*input, &*api) };
    let cache = unsafe { cbm_ht_create(1024) };
    let mut error = ffi_output::c_str(c"");
    if !cache.is_null() {
        error = ptr::null();
        for id in 0..input.count {
            error = input.file(api, cache, id);
            if !error.is_null() {
                break;
            }
        }
    }
    unsafe { cbm_ht_free(cache) };
    input.standard_namespaces();
    if error.is_null() {
        unsafe { ffi_output::written(input.files, input.count as usize) };
    }
    error
}
