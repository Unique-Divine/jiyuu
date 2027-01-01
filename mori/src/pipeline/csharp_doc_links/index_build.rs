//! Build the C# resolver's index in dependency order.

mod nodes;
mod tables;

use super::{
    entities::Entity,
    units::{MsbuildTotals, Unit},
};
use crate::ffi_output;
use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::fmt::Display;
use std::io::Write;
use std::ptr;

const AMBIGUITY_REASONS: usize = 6;
const LOG_INFO: c_int = 1;
const LOG_WARN: c_int = 2;
const LOG_ERROR: c_int = 3;

unsafe extern "C" {
    fn cbm_log(level: c_int, message: *const c_char, ...);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_log_ambiguous(
    counts: *const [u64; AMBIGUITY_REASONS],
) {
    // SAFETY: The caller supplies the six counts in cs_why_t order.
    let counts = unsafe { *counts };
    if counts.into_iter().fold(0u64, u64::wrapping_add) == 0 {
        return;
    }

    let values = counts.map(decimal);
    // SAFETY: Each stack buffer contains a decimal count and a NUL terminator.
    unsafe {
        ffi_output::written(values.as_ptr(), values.len());
        cbm_log(
            LOG_INFO,
            c"doc_links.cs.ambiguous".as_ptr(),
            c"scope_rules".as_ptr(),
            values[0].as_ptr().cast::<c_char>(),
            c"shared_trees".as_ptr(),
            values[1].as_ptr().cast::<c_char>(),
            c"assemblies".as_ptr(),
            values[2].as_ptr().cast::<c_char>(),
            c"flavours".as_ptr(),
            values[3].as_ptr().cast::<c_char>(),
            c"unseen_parts".as_ptr(),
            values[4].as_ptr().cast::<c_char>(),
            c"limits".as_ptr(),
            values[5].as_ptr().cast::<c_char>(),
            ptr::null::<c_char>(),
        );
    }
}

fn decimal(value: impl Display) -> [u8; 21] {
    let mut bytes = [0; 21];
    let result = write!(&mut bytes[..], "{value}");
    debug_assert!(result.is_ok());
    bytes
}

#[repr(C)]
struct IndexLog {
    entities: *const Entity,
    units: *const Unit,
    entity_count: c_int,
    unit_count: c_int,
    files: c_int,
    groups: c_int,
    shared: c_int,
    project_files: c_int,
    quarantined: c_uint,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_log_index(
    index: *const IndexLog,
    msbuild: *const MsbuildTotals,
) {
    // SAFETY: The build supplies its completed entity and unit tables and totals.
    let (index, msbuild) = unsafe { (&*index, &*msbuild) };
    let incomplete = (0..index.entity_count)
        .filter(|&id| unsafe { (*index.entities.add(id as usize)).incomplete })
        .count() as c_int;
    let open = (0..index.unit_count)
        .filter(|&id| unsafe { (*index.units.add(id as usize)).open })
        .count() as c_int;
    let counts = [
        i64::from(index.files),
        i64::from(index.entity_count),
        i64::from(index.unit_count - index.shared),
        i64::from(index.groups),
        i64::from(index.shared),
        i64::from(incomplete),
        i64::from(index.quarantined),
        i64::from(index.project_files),
        i64::from(msbuild.unevaluable),
        i64::from(msbuild.outside),
        i64::from(open),
    ];
    let values = counts.map(decimal);
    unsafe {
        ffi_output::written(values.as_ptr(), values.len());
        cbm_log(
            LOG_INFO,
            c"doc_links.cs.index".as_ptr(),
            c"files".as_ptr(),
            values[0].as_ptr().cast::<c_char>(),
            c"types".as_ptr(),
            values[1].as_ptr().cast::<c_char>(),
            c"projects".as_ptr(),
            values[2].as_ptr().cast::<c_char>(),
            c"assemblies".as_ptr(),
            values[3].as_ptr().cast::<c_char>(),
            c"shared_trees".as_ptr(),
            values[4].as_ptr().cast::<c_char>(),
            c"incomplete_types".as_ptr(),
            values[5].as_ptr().cast::<c_char>(),
            c"quarantined_names".as_ptr(),
            values[6].as_ptr().cast::<c_char>(),
            ptr::null::<c_char>(),
        );
        cbm_log(
            LOG_INFO,
            c"doc_links.cs.msbuild".as_ptr(),
            c"project_files".as_ptr(),
            values[7].as_ptr().cast::<c_char>(),
            c"unevaluable".as_ptr(),
            values[8].as_ptr().cast::<c_char>(),
            c"imports_outside".as_ptr(),
            values[9].as_ptr().cast::<c_char>(),
            c"open_projects".as_ptr(),
            values[10].as_ptr().cast::<c_char>(),
            ptr::null::<c_char>(),
        );
    }
}

#[unsafe(no_mangle)]
extern "C" fn mori_cs_doclink_log_rejected(files: c_int, references: u64) {
    let files = decimal(files);
    let references = decimal(references);
    unsafe {
        ffi_output::written(files.as_ptr(), files.len());
        ffi_output::written(references.as_ptr(), references.len());
        cbm_log(
            LOG_WARN,
            c"doc_links.cs.rejected_scopes".as_ptr(),
            c"files".as_ptr(),
            files.as_ptr().cast::<c_char>(),
            c"references".as_ptr(),
            references.as_ptr().cast::<c_char>(),
            ptr::null::<c_char>(),
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_log_build_failure(
    step: *const c_char,
    reason: *const c_char,
    path: *const c_char,
) {
    let path = if path.is_null() { c"".as_ptr() } else { path };
    // SAFETY: The native build supplies NUL-terminated diagnostic fields.
    unsafe {
        cbm_log(
            LOG_ERROR,
            c"doc_links.cs.error".as_ptr(),
            c"step".as_ptr(),
            step,
            c"reason".as_ptr(),
            reason,
            c"file".as_ptr(),
            path,
            ptr::null::<c_char>(),
        );
    }
}

type Step = unsafe extern "C" fn(*mut c_void) -> bool;
type InputStep = unsafe extern "C" fn(*mut c_void, *const c_void) -> bool;

#[repr(C)]
struct Builder {
    allocate: unsafe extern "C" fn() -> *mut c_void,
    tables: InputStep,
    files: unsafe extern "C" fn(*mut c_void, *const c_void) -> *const c_char,
    project_usings:
        unsafe extern "C" fn(*mut c_void, *mut MsbuildTotals) -> bool,
    entities: Step,
    entity_units: Step,
    complete_declarations: Step,
    type_names: Step,
    join_projects: unsafe extern "C" fn(*mut c_void),
    graph_nodes: InputStep,
    declarations: Step,
    member_names: Step,
    extra_parts: Step,
    import_names: Step,
    using_targets: Step,
    base_types: Step,
    open_bases: Step,
    oom: unsafe extern "C" fn(*mut c_void) -> bool,
    finish: unsafe extern "C" fn(*mut c_void, *const MsbuildTotals),
    failed: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        *const c_char,
        *const c_char,
    ) -> *mut c_void,
}

impl Builder {
    fn fail(&self, index: *mut c_void, step: &CStr) -> *mut c_void {
        unsafe {
            (self.failed)(
                index,
                ffi_output::c_str(step),
                ffi_output::c_str(c"alloc"),
                ptr::null(),
            )
        }
    }

    fn build(&self, input: *const c_void, usings_only: bool) -> *mut c_void {
        let index = unsafe { (self.allocate)() };
        if index.is_null() {
            return index;
        }
        if !unsafe { (self.tables)(index, input) } {
            return self.fail(index, c"tables");
        }
        let bad_scope = unsafe { (self.files)(index, input) };
        if !bad_scope.is_null() {
            let reason = if unsafe { *bad_scope } == 0 {
                c"alloc"
            } else {
                c"bad_scope"
            };
            return unsafe {
                (self.failed)(
                    index,
                    ffi_output::c_str(c"scopes"),
                    ffi_output::c_str(reason),
                    bad_scope,
                )
            };
        }
        let mut msbuild = MsbuildTotals::default();
        unsafe { ffi_output::written(&raw const msbuild, 1) };
        if !unsafe { (self.project_usings)(index, &mut msbuild) } {
            return self.fail(index, c"projects");
        }
        if usings_only {
            return index;
        }
        if ![
            self.entities,
            self.entity_units,
            self.complete_declarations,
            self.type_names,
        ]
        .into_iter()
        .all(|step| unsafe { step(index) })
        {
            return self.fail(index, c"entities");
        }
        unsafe { (self.join_projects)(index) };
        if !unsafe { (self.graph_nodes)(index, input) }
            || ![self.declarations, self.member_names, self.extra_parts]
                .into_iter()
                .all(|step| unsafe { step(index) })
        {
            return self.fail(index, c"nodes");
        }
        if !unsafe { (self.import_names)(index) && (self.using_targets)(index) }
        {
            return self.fail(index, c"usings");
        }
        if !unsafe {
            (self.base_types)(index)
                && (self.open_bases)(index)
                && !(self.oom)(index)
        } {
            return self.fail(index, c"bases");
        }
        unsafe { (self.finish)(index, &msbuild) };
        index
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_build(
    api: *const Builder,
    input: *const c_void,
    usings_only: bool,
) -> *mut c_void {
    // SAFETY: The native driver supplies a live build input and static callbacks.
    unsafe { &*api }.build(input, usings_only)
}
