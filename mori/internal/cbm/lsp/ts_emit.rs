//! Resolved calls, references, and diagnostics produced by the TypeScript resolver.

use std::ffi::{c_char, c_uint, c_void};
use std::ptr::{from_ref, null};

use crate::native_tree::RawNode;
use crate::resolver::SourceSite;
use crate::ts_type_text::ffi::mark_written;

const CALL: c_uint = 0;
const REFERENCE: c_uint = 1;
const UNRESOLVED: c_uint = 2;

#[repr(C)]
struct ResolvedCall {
    caller_qn: *const c_char,
    callee_qn: *const c_char,
    strategy: *const c_char,
    confidence: f32,
    reason: *const c_char,
    kind: c_uint,
    site: SourceSite,
    callee_sig: *const c_char,
}

type Push = unsafe extern "C" fn(*mut c_void, *mut c_void, *const ResolvedCall);

/// # Safety
/// The caller lends the arena, output list, names, and site node through the
/// callback. The output list may keep the input strings as long as the arena.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_emit_call(
    output: *mut c_void,
    arena: *mut c_void,
    caller: *const c_char,
    callee: *const c_char,
    strategy: *const c_char,
    confidence: f32,
    reason: *const c_char,
    site: RawNode,
    mode: c_uint,
    push: Push,
) {
    if output.is_null() || caller.is_null() {
        return;
    }
    let (callee, strategy, confidence, kind) = match mode {
        CALL | REFERENCE
            if !callee.is_null() && (mode == CALL || !site.is_null()) =>
        {
            let default = if mode == CALL {
                c"lsp_ts"
            } else {
                c"lsp_ts_value_reference"
            };
            let strategy = if strategy.is_null() {
                default.as_ptr()
            } else {
                strategy
            };
            (callee, strategy, confidence, mode)
        }
        UNRESOLVED => {
            let callee = if callee.is_null() {
                c"?".as_ptr()
            } else {
                callee
            };
            (callee, c"lsp_unresolved".as_ptr(), 0.0, CALL)
        }
        _ => return,
    };
    let (start, end) = if site.is_null() {
        (0, 0)
    } else {
        // SAFETY: A non-null site node borrows the caller's live syntax tree.
        let bytes = unsafe { site.range() };
        (bytes.start as u32, bytes.end as u32)
    };
    let row = ResolvedCall {
        caller_qn: caller,
        callee_qn: callee,
        strategy,
        confidence,
        reason,
        kind,
        site: SourceSite {
            start,
            end,
            origin: 0,
        },
        callee_sig: null(),
    };
    mark_written(std::slice::from_ref(&row));
    // SAFETY: The C callback copies the record before returning.
    unsafe { push(output, arena, from_ref(&row)) };
}
