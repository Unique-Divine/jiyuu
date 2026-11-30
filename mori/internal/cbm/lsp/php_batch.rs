//! Store PHP call rows and copy batch results into the caller's arena.

use std::ffi::{c_char, c_int, c_void};
use std::ptr;

use crate::native_parser::RawTree;
use crate::native_resolved_calls::{Call, Calls};
use crate::native_type_registry::Arena;
use crate::php_resolver::native::PhpContext;
use crate::php_run::{cbm_arena_destroy, cbm_arena_init};

#[repr(C)]
struct BatchFile {
    source: *const c_char,
    len: c_int,
    module: *const c_char,
    tree: *mut RawTree,
    defs: *mut c_void,
    def_count: c_int,
    import_names: *const *const c_char,
    import_qns: *const *const c_char,
    import_count: c_int,
}

#[repr(C)]
pub(crate) struct CallSiteView {
    pub(crate) source: *const c_char,
    pub(crate) len: c_int,
    pub(crate) calls: *mut Calls,
    arena: *mut Arena,
    caller: *const c_char,
}

unsafe extern "C" {
    pub(crate) fn cbm_php_call_site_view(ctx: *const PhpContext)
    -> CallSiteView;
    fn cbm_php_push_call(calls: *mut Calls, arena: *mut Arena, row: &Call);
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn cbm_run_php_lsp_cross(
        arena: *mut Arena,
        source: *const c_char,
        len: c_int,
        module: *const c_char,
        defs: *mut c_void,
        def_count: c_int,
        import_names: *const *const c_char,
        import_qns: *const *const c_char,
        import_count: c_int,
        tree: *mut RawTree,
        out: &mut Calls,
    );
}

/// # Safety
/// C lends the live output arena, writable scratch arena storage, and arrays
/// of file_count input and output entries. Each file's strings and cached
/// tree live until the batch returns.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_php_run_batch_rust(
    arena: *mut Arena,
    scratch: *mut Arena,
    files: *const BatchFile,
    file_count: c_int,
    out: *mut Calls,
) {
    if arena.is_null() || files.is_null() || file_count <= 0 || out.is_null() {
        return;
    }
    for i in 0..file_count as usize {
        let file = unsafe { &*files.add(i) };
        let dst = unsafe { out.add(i) };
        unsafe { dst.write(Calls::EMPTY) };
        if !file.source.is_null() && file.len > 0 {
            let mut temporary = Calls::EMPTY;
            unsafe {
                cbm_arena_init(scratch);
                cbm_ffi_mark_written(
                    ptr::from_ref(&temporary).cast(),
                    size_of::<Calls>(),
                );
                cbm_run_php_lsp_cross(
                    scratch,
                    file.source,
                    file.len,
                    file.module,
                    file.defs,
                    file.def_count,
                    file.import_names,
                    file.import_qns,
                    file.import_count,
                    file.tree,
                    &mut temporary,
                );
                dst.write(temporary.copy_to(arena));
                cbm_arena_destroy(scratch);
            }
        }
        unsafe { cbm_ffi_mark_written(dst.cast(), size_of::<Calls>()) };
    }
}

/// # Safety
/// The file context and non-null names borrow the live file and output arena.
pub(crate) unsafe fn emit_call(
    ctx: *const PhpContext,
    callee: *const c_char,
    strategy: *const c_char,
    confidence: f32,
    reason: *const c_char,
    kind: c_int,
) {
    let view = unsafe { cbm_php_call_site_view(ctx) };
    if view.calls.is_null() || view.caller.is_null() || callee.is_null() {
        return;
    }
    let row = Call {
        caller: view.caller,
        callee,
        strategy,
        confidence,
        reason,
        kind,
        start: 0,
        end: 0,
        source_origin: 0,
        callee_sig: ptr::null(),
    };
    unsafe { cbm_php_push_call(view.calls, view.arena, &row) };
}
