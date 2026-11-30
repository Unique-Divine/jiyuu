//! Build the C# resolver's index in dependency order.

mod nodes;
mod tables;

use crate::ffi_output;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

#[repr(C)]
#[derive(Default)]
struct MsbuildTotals {
    unevaluable: c_int,
    outside: c_int,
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

    fn build(&self, input: *const c_void) -> *mut c_void {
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
) -> *mut c_void {
    // SAFETY: The native driver supplies a live build input and static callbacks.
    unsafe { &*api }.build(input)
}
