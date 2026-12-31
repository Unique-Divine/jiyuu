//! Collect source and MSBuild using directives for each C# project.

use super::super::scope::{Using, files::File};
use super::{MsbuildTotals, NONE, Unit, parent};
use crate::ffi_output;
use crate::native_hash_table::{HashTable, cbm_ht_get};
use std::cmp::Ordering;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::MaybeUninit;
use std::{ptr, slice};

#[repr(C)]
struct MsbuildUsing {
    kind: u8,
    alias: *const c_char,
    target: *const c_char,
}

#[repr(C)]
struct MsbuildResult {
    usings: *const MsbuildUsing,
    count: c_int,
    open: bool,
    unevaluable: c_int,
    outside: c_int,
    memory: *mut c_void,
}

unsafe extern "C" {
    fn cbm_msb_has(model: *const c_void, path: *const c_char) -> bool;
    fn cbm_msb_known_sdks(model: *const c_void, path: *const c_char) -> bool;
    fn cbm_msb_eval_context_new(model: *const c_void) -> *mut c_void;
    fn cbm_msb_eval_context_free(context: *mut c_void);
    fn cbm_msb_eval_context_eval(
        context: *mut c_void,
        path: *const c_char,
        out: *mut MsbuildResult,
    ) -> bool;
    fn cbm_msb_result_free(result: *mut MsbuildResult);
}

#[repr(C)]
struct Inputs {
    index: *mut c_void,
    allocate: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
    duplicate:
        unsafe extern "C" fn(*mut c_void, *const c_char, usize) -> *const c_char,
    files: *const File,
    file_count: c_int,
    units: *mut Unit,
    unit_count: c_int,
    unit_by_dir: *const HashTable,
    projects: *const *const c_char,
    project_count: c_int,
    model: *const c_void,
    oom: *const bool,
}

fn compare(left: &Using, right: &Using) -> Ordering {
    // SAFETY: Native scope names live in the index arena.
    left.kind.cmp(&right.kind).then_with(|| unsafe {
        CStr::from_ptr(left.alias)
            .cmp(CStr::from_ptr(right.alias))
            .then_with(|| {
                CStr::from_ptr(left.target).cmp(CStr::from_ptr(right.target))
            })
    })
}

impl Inputs {
    fn append(
        &self,
        unit: &mut Unit,
        kind: u8,
        alias: *const c_char,
        target: *const c_char,
    ) -> bool {
        if unit.using_count >= unit.using_capacity {
            let count = unit.using_count as usize;
            let capacity = (count * 2).max(8);
            // SAFETY: The builder owns the writable unit table and its arena.
            let moved = unsafe {
                (self.allocate)(self.index, capacity * size_of::<Using>())
            }
            .cast::<Using>();
            if moved.is_null() {
                return false;
            }
            if count > 0 {
                unsafe {
                    ptr::copy_nonoverlapping(unit.usings, moved, count);
                    ffi_output::written(moved, count);
                }
            }
            unit.usings = moved;
            unit.using_capacity = capacity as c_int;
        }
        let duplicate = |name: *const c_char| unsafe {
            let name = if name.is_null() {
                c""
            } else {
                CStr::from_ptr(name)
            };
            (self.duplicate)(
                self.index,
                ffi_output::c_str(name),
                name.to_bytes().len(),
            )
        };
        let alias = duplicate(alias);
        let target = duplicate(target);
        if alias.is_null() || target.is_null() {
            return false;
        }
        unsafe {
            ffi_output::write(
                unit.usings.add(unit.using_count as usize),
                Using {
                    kind,
                    alias,
                    target,
                    global: true,
                    namespace: NONE,
                    entity: NONE,
                    ..Using::default()
                },
            );
        }
        unit.using_count += 1;
        true
    }

    fn collect_source(&self) -> bool {
        for id in 0..self.file_count as usize {
            let file = unsafe { &*self.files.add(id) };
            if file.unit < 0 {
                continue;
            }
            let unit = unsafe { &mut *self.units.add(file.unit as usize) };
            for i in 0..file.using_count as usize {
                let directive = unsafe { &*file.usings.add(i) };
                if directive.global
                    && !self.append(
                        unit,
                        directive.kind,
                        directive.alias,
                        directive.target,
                    )
                {
                    return false;
                }
            }
        }
        true
    }

    fn collect_project(
        &self,
        context: *mut c_void,
        project: *const c_char,
        totals: &mut MsbuildTotals,
    ) -> bool {
        let path = unsafe { CStr::from_ptr(project) };
        let directory = unsafe {
            (self.duplicate)(self.index, project, parent(path.to_bytes()))
        };
        if directory.is_null() {
            return true;
        }
        let unit = unsafe { cbm_ht_get(self.unit_by_dir, directory) } as isize;
        if unit <= 0 {
            return true;
        }
        let unit = unsafe { &mut *self.units.add(unit as usize - 1) };
        if !unsafe { cbm_msb_has(self.model, project) } {
            totals.unevaluable += 1;
            unit.open = true;
            return true;
        }
        let mut result = MaybeUninit::uninit();
        if !unsafe {
            cbm_msb_eval_context_eval(context, project, result.as_mut_ptr())
        } {
            return false;
        }
        let mut result = unsafe { result.assume_init() };
        let ok = (0..result.count as usize).all(|id| {
            let directive = unsafe { &*result.usings.add(id) };
            self.append(unit, directive.kind, directive.alias, directive.target)
        });
        unit.open |= result.open;
        unit.unread |= result.unevaluable > 0
            || result.outside > 0
            || !unsafe { cbm_msb_known_sdks(self.model, project) };
        totals.unevaluable += result.unevaluable;
        totals.outside += result.outside;
        unsafe {
            ffi_output::written(&raw const result, 1);
            cbm_msb_result_free(&mut result);
        }
        ok
    }

    fn dedup(&self) {
        for id in 0..self.unit_count as usize {
            let unit = unsafe { &mut *self.units.add(id) };
            if unit.using_count < 2 {
                continue;
            }
            let directives = unsafe {
                slice::from_raw_parts_mut(unit.usings, unit.using_count as usize)
            };
            directives.sort_unstable_by(compare);
            let mut unique = 1;
            for next in 1..directives.len() {
                if compare(&directives[unique - 1], &directives[next])
                    != Ordering::Equal
                {
                    directives[unique] = directives[next];
                    unique += 1;
                }
            }
            ffi_output::rows(&directives[..unique]);
            unit.using_count = unique as c_int;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_collect_using_directives(
    input: *const Inputs,
    totals: *mut MsbuildTotals,
) -> bool {
    // SAFETY: The C builder owns the file, unit, and project rows in this call.
    let (input, totals) = unsafe { (&*input, &mut *totals) };
    if !input.collect_source() {
        return false;
    }
    let context = unsafe { cbm_msb_eval_context_new(input.model) };
    if context.is_null() {
        return false;
    }
    let collected = (0..input.project_count as usize).all(|id| {
        input.collect_project(
            context,
            unsafe { *input.projects.add(id) },
            totals,
        )
    });
    unsafe { cbm_msb_eval_context_free(context) };
    if collected {
        input.dedup();
    }
    collected && !unsafe { *input.oom }
}
