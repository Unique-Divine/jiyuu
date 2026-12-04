//! Construct and publish C-family resolver rows.

use std::ffi::{CStr, c_char};
use std::ptr;

use crate::ffi_output::{c_str, written};
use crate::native_calls::{CallArray, NativeCall};
use crate::native_type_registry::{Arena, cbm_arena_sprintf, cbm_arena_strdup};
use crate::resolver::SourceSite;

const INVOCATION: u32 = 0;
const CALL_REFERENCE: u32 = 1;
const FIELD_REFERENCE: u32 = 2;
const UNRESOLVED: u32 = 3;

/// Matches CLSPCallOutput. The caller supplies live arena and output storage
/// and keeps all non-null input strings valid through emission.
#[repr(C)]
struct CallOutput {
    arena: *mut Arena,
    rows: *mut CallArray,
    caller: *const c_char,
    owner_error: *mut bool,
    site: SourceSite,
}

unsafe extern "C" {
    fn cbm_c_push_output(
        rows: *mut CallArray,
        arena: *mut Arena,
        row: *const NativeCall,
    );
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_emit_output(
    output: &CallOutput,
    operation: u32,
    target: *const c_char,
    detail: *const c_char,
    strategy: *const c_char,
    confidence: f32,
) {
    let mut row = NativeCall {
        caller: output.caller,
        callee: target,
        strategy,
        confidence,
        reason: detail,
        kind: INVOCATION,
        site: output.site,
        signature: ptr::null(),
    };
    if operation != FIELD_REFERENCE
        && (output.rows.is_null()
            || output.caller.is_null()
            || (operation != UNRESOLVED && target.is_null()))
    {
        return;
    }

    // SAFETY: The C adapters lend live objects and valid NUL-terminated
    // strings. Owner-aware callers provide a writable failure flag.
    unsafe {
        match operation {
            INVOCATION => {}
            UNRESOLVED => {
                if target.is_null() {
                    row.callee = c_str(c"?");
                }
                row.strategy = c_str(c"lsp_unresolved");
            }
            CALL_REFERENCE => {
                let leaf = CStr::from_ptr(target)
                    .to_bytes()
                    .rsplit(|byte| *byte == b'.')
                    .next()
                    .unwrap_or_default();
                row.kind = CALL_REFERENCE;
                row.confidence = 0.95;
                row.strategy = if !detail.is_null()
                    && CStr::from_ptr(detail).to_bytes() != leaf
                {
                    c_str(c"lsp_callable_alias")
                } else {
                    c_str(c"lsp_callable_value")
                };
            }
            FIELD_REFERENCE => {
                row.kind = FIELD_REFERENCE;
                row.confidence = 0.95;
                row.callee = cbm_arena_sprintf(
                    output.arena,
                    c_str(c"%s.%s"),
                    target,
                    detail,
                );
                if row.callee.is_null() {
                    return;
                }
                row.strategy = c_str(c"lsp_field_access");
                row.reason = ptr::null();
            }
            _ => return,
        }

        // Owner-aware results can outlive the definition and registry arenas.
        if !output.owner_error.is_null() {
            for text in [
                &mut row.caller,
                &mut row.callee,
                &mut row.strategy,
                &mut row.reason,
            ] {
                if !text.is_null() {
                    *text = cbm_arena_strdup(output.arena, *text);
                    if text.is_null() {
                        *output.owner_error = true;
                        return;
                    }
                }
            }
        }
        written(&raw const row, 1);
        cbm_c_push_output(output.rows, output.arena, &raw const row);
    }
}
