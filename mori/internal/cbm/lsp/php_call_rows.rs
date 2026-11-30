//! Store PHP call rows and write their source spans.

use std::ffi::{c_char, c_int, c_void};
use std::ptr;

use crate::native_type_registry::Arena;
use crate::php_resolver::native::PhpContext;

#[repr(C)]
struct Call {
    caller: *const c_char,
    callee: *const c_char,
    strategy: *const c_char,
    confidence: f32,
    reason: *const c_char,
    kind: c_int,
    start: u32,
    end: u32,
    source_origin: c_int,
    callee_sig: *const c_char,
}

#[repr(C)]
pub(crate) struct Calls {
    items: *mut Call,
    pub(crate) count: c_int,
    capacity: c_int,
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
}

impl Calls {
    /// # Safety
    /// The buffer still borrows initialized rows in its arena, and first is nonnegative.
    pub(crate) unsafe fn span_from(
        &mut self,
        first: c_int,
        start: u32,
        end: u32,
    ) {
        for i in first..self.count {
            // The native resolver appended these rows to the file arena.
            let row = unsafe { &mut *self.items.add(i as usize) };
            row.start = start;
            row.end = end;
            unsafe {
                cbm_ffi_mark_written(
                    ptr::addr_of!(row.start).cast(),
                    2 * size_of::<u32>(),
                )
            };
        }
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
