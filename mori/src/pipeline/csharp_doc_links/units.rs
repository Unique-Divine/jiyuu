//! Group C# files into project directories and project-less source trees.

mod global_usings;

mod links;
pub(crate) use links::mori_cs_project_may_link;

mod projects;

use super::scope::{Using, UsingIndex};
use crate::ffi_output;
use crate::native_hash_table::{HashTable, cbm_ht_get, cbm_ht_set};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

const NONE: c_int = -1;
const INITIAL_CAPACITY: c_int = 64;

#[repr(C)]
#[derive(Default)]
pub(super) struct MsbuildTotals {
    pub(super) unevaluable: c_int,
    pub(super) outside: c_int,
}

#[repr(C)]
pub(super) struct Unit {
    directory: *const c_char,
    pub(super) group: c_int,
    reference: bool,
    pub(super) usings: *mut Using,
    pub(super) using_count: c_int,
    using_capacity: c_int,
    pub(super) using_index: UsingIndex,
    pub(super) open: bool,
    pub(super) unread: bool,
}

#[repr(C)]
struct ProjectDirectory {
    count: c_int,
    stem: *const c_char,
}

#[repr(C)]
struct UnitTables {
    index: *mut c_void,
    allocate: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
    duplicate: unsafe extern "C" fn(*mut c_void, *const c_char) -> *const c_char,
    units: *mut *mut Unit,
    count: *mut c_int,
    capacity: *mut c_int,
    groups: *mut c_int,
    shared: *mut c_int,
    by_directory: *mut HashTable,
    project_dirs: *const HashTable,
    project_above: *const HashTable,
    group_by_stem: *mut HashTable,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct UnitResult {
    unit: c_int,
    visits: u64,
}

fn parent(path: &[u8]) -> usize {
    path.iter().rposition(|&byte| byte == b'/').unwrap_or(0)
}

fn get(table: *const HashTable, key: *const c_char) -> isize {
    // SAFETY: Directory keys and project stems are NUL-terminated native strings.
    (unsafe { cbm_ht_get(table, key) }) as isize
}

fn insert(table: *mut HashTable, key: *const c_char, value: isize) {
    // SAFETY: The key belongs to the arena. The encoded value is never dereferenced.
    unsafe {
        cbm_ht_set(table, key, ptr::without_provenance_mut(value as usize))
    };
}

impl UnitTables {
    fn new_group(&self, project: &ProjectDirectory) -> c_int {
        if project.count == 1 {
            let found = get(self.group_by_stem, project.stem);
            if found > 0 {
                return (found - 1) as c_int;
            }
        }
        // SAFETY: The index builder owns the assembly counter.
        let group = unsafe { *self.groups };
        unsafe { *self.groups = group + 1 };
        if project.count == 1 {
            insert(self.group_by_stem, project.stem, (group + 1) as isize);
        }
        group
    }

    fn unit(
        &self,
        directory: &CStr,
        project: Option<&ProjectDirectory>,
    ) -> Option<c_int> {
        let found = get(self.by_directory, directory.as_ptr());
        if found > 0 {
            return Some((found - 1) as c_int);
        }
        // SAFETY: The index builder owns the unit array and its counters.
        let (id, capacity) = unsafe { (*self.count, *self.capacity) };
        if id >= capacity {
            let next = if capacity > 0 {
                capacity.checked_mul(2)?
            } else {
                INITIAL_CAPACITY
            };
            let bytes = (next as usize).checked_mul(size_of::<Unit>())?;
            let rows =
                unsafe { (self.allocate)(self.index, bytes) }.cast::<Unit>();
            if rows.is_null() {
                return None;
            }
            unsafe {
                if id > 0 {
                    ptr::copy_nonoverlapping(*self.units, rows, id as usize);
                    ffi_output::written(rows, id as usize);
                }
                *self.units = rows;
                *self.capacity = next;
            }
        }
        let stored = unsafe { (self.duplicate)(self.index, directory.as_ptr()) };
        if stored.is_null() {
            return None;
        }
        let mut unit = Unit {
            directory: stored,
            group: NONE,
            reference: false,
            usings: ptr::null_mut(),
            using_count: 0,
            using_capacity: 0,
            using_index: UsingIndex::default(),
            open: false,
            unread: false,
        };
        if let Some(project) = project {
            let basename =
                directory.to_bytes().rsplit(|&byte| byte == b'/').next();
            unit.reference = basename.is_some_and(|name| name == b"ref");
            unit.group = self.new_group(project);
        } else {
            unsafe { *self.shared += 1 };
        }
        // SAFETY: Capacity is reserved and this directory key lives with the index.
        unsafe {
            let row = (*self.units).add(id as usize);
            row.write(unit);
            ffi_output::written(row, 1);
            *self.count = id + 1;
        }
        insert(self.by_directory, stored, (id + 1) as isize);
        Some(id)
    }
}

struct Directory<'a> {
    path: &'a [u8],
    scratch: Vec<u8>,
    visits: u64,
}

impl Directory<'_> {
    fn at(&mut self, len: usize) -> &CStr {
        self.scratch[..len].copy_from_slice(&self.path[..len]);
        self.truncate(len)
    }

    fn truncate(&mut self, len: usize) -> &CStr {
        self.scratch[len] = 0;
        ffi_output::bytes(&self.scratch[..=len]);
        // SAFETY: Path bytes have no interior NUL, and the buffer ends at the terminator.
        unsafe { CStr::from_bytes_with_nul_unchecked(&self.scratch[..=len]) }
    }

    fn tree_root(
        &mut self,
        tables: &UnitTables,
        len: usize,
        memo: isize,
    ) -> (usize, bool) {
        if memo < NONE as isize {
            return ((-(memo + 2)) as usize, true);
        }
        if get(tables.project_above, self.at(len).as_ptr()) != 0 {
            return (len, false);
        }
        let mut root = len;
        while root > 0 {
            self.visits += 1;
            let up = parent(&self.path[..root]);
            if get(tables.project_above, self.truncate(up).as_ptr()) != 0 {
                break;
            }
            root = up;
        }
        (root, true)
    }

    fn resolve(
        &mut self,
        tables: &UnitTables,
        memo_table: *mut HashTable,
    ) -> Option<c_int> {
        let len = parent(self.path);
        let mut current = len;
        self.at(len);
        let (mut unit, memo) = loop {
            self.visits += 1;
            let directory = self.truncate(current);
            let memo = get(memo_table, directory.as_ptr());
            if memo > 0 {
                break (Some((memo - 1) as c_int), memo);
            }
            let project =
                unsafe { cbm_ht_get(tables.project_dirs, directory.as_ptr()) }
                    .cast::<ProjectDirectory>();
            // SAFETY: A non-null table value points to a project directory in the arena.
            if let Some(project) = unsafe { project.as_ref() } {
                break (Some(tables.unit(directory, Some(project))?), memo);
            }
            if memo < 0 || current == 0 {
                break (None, memo);
            }
            current = parent(&self.path[..current]);
        };
        let tree = unit.is_none().then(|| self.tree_root(tables, len, memo));
        let mut path_len = len;
        loop {
            let directory = self.at(path_len);
            if get(memo_table, directory.as_ptr()) == 0 {
                let key = unsafe {
                    (tables.duplicate)(tables.index, directory.as_ptr())
                };
                if key.is_null() {
                    return None;
                }
                let known = if let Some((root, complete)) = tree {
                    if complete && path_len >= root {
                        -((root + 2) as isize)
                    } else {
                        NONE as isize
                    }
                } else {
                    (unit.unwrap_or(NONE) + 1) as isize
                };
                insert(memo_table, key, known);
            }
            if path_len <= current {
                break;
            }
            path_len = parent(&self.path[..path_len]);
        }
        if let Some((root, _)) = tree {
            unit = tables.unit(self.at(root), None);
        }
        unit
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_unit_for_file(
    tables: *const UnitTables,
    memo: *mut HashTable,
    path: *const c_char,
    out: *mut UnitResult,
) {
    // SAFETY: The builder owns the native tables and a NUL-terminated relative path.
    let (tables, path) = unsafe { (&*tables, CStr::from_ptr(path)) };
    let path = path.to_bytes();
    let capacity = parent(path) + 1;
    let mut scratch = Vec::new();
    let result = if scratch.try_reserve_exact(capacity).is_ok() {
        scratch.resize(capacity, 0);
        let mut directory = Directory {
            path,
            scratch,
            visits: 0,
        };
        let unit = directory.resolve(tables, memo).unwrap_or(NONE);
        UnitResult {
            unit,
            visits: directory.visits,
        }
    } else {
        UnitResult {
            unit: NONE,
            visits: 0,
        }
    };
    unsafe { ffi_output::write(out, result) };
}
