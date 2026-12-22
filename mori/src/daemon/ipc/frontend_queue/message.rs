//! What the stdio session reads from JSON-RPC messages. The C parser stays the
//! only parser, so the client and the daemon agree on every message.

use std::ffi::{CStr, CString, c_char, c_int};
use std::mem::zeroed;
use std::ptr::null;

use crate::ffi_output;

const CANCELLED_CODE: c_int = -32800;
const CANCELLED: &CStr = c"Request cancelled";
/// The second sentence is CBM_MCP_INDEX_ASYNC_HINT in mcp/mcp.h (#2144).
const INDEX_CANCELLED: &CStr = c"Request cancelled. Long indexes can exceed an MCP client's per-call deadline: retry with index_repository(repo_path=..., async: true), then poll index_repository(repo_path=..., status: true) until state is succeeded, failed or cancelled.";

/// cbm_jsonrpc_request_t
#[repr(C)]
struct NativeRequest {
    jsonrpc: *const c_char,
    method: *const c_char,
    id: i64,
    id_str: *const c_char,
    has_id: bool,
    params_raw: *const c_char,
}

/// cbm_jsonrpc_response_t
#[repr(C)]
struct NativeResponse {
    id: i64,
    id_str: *const c_char,
    result_json: *const c_char,
    error_json: *const c_char,
    error_code: c_int,
}

unsafe extern "C" {
    fn cbm_jsonrpc_parse(line: *const c_char, out: *mut NativeRequest) -> c_int;
    fn cbm_jsonrpc_request_free(request: *mut NativeRequest);
    fn cbm_jsonrpc_format_response(
        response: *const NativeResponse,
    ) -> *mut c_char;
    fn cbm_mcp_get_string_arg(
        args: *const c_char,
        key: *const c_char,
    ) -> *mut c_char;
    pub(super) fn cbm_mcp_cancel_request_matches(
        params: *const c_char,
        id: i64,
        id_str: *const c_char,
    ) -> bool;
}

/// A parsed message. It owns the strings of the native request.
pub(super) struct Request(NativeRequest);

impl Drop for Request {
    fn drop(&mut self) {
        // SAFETY: The parser filled this request, and it is freed once.
        unsafe { cbm_jsonrpc_request_free(&mut self.0) };
    }
}

unsafe fn is(value: *const c_char, expected: &CStr) -> bool {
    // SAFETY: The caller passes a live C string or NULL.
    !value.is_null() && unsafe { CStr::from_ptr(value) } == expected
}

impl Request {
    /// # Safety
    /// `message` must be a live C string or NULL.
    pub(super) unsafe fn parse(message: *const c_char) -> Option<Self> {
        if message.is_null() {
            return None;
        }
        // SAFETY: Every field is valid when zeroed.
        unsafe {
            let mut request = zeroed();
            (cbm_jsonrpc_parse(message, &mut request) == 0)
                .then_some(Self(request))
        }
    }

    /// Only a notification with this exact method cancels anything.
    pub(super) unsafe fn cancellation(message: *const c_char) -> Option<Self> {
        unsafe { Self::parse(message) }.filter(|request| {
            !request.0.has_id
                && unsafe { is(request.0.method, c"notifications/cancelled") }
        })
    }

    pub(super) fn has_id(&self) -> bool {
        self.0.has_id
    }

    pub(super) fn id(&self) -> i64 {
        self.0.id
    }

    pub(super) fn id_str(&self) -> *const c_char {
        self.0.id_str
    }

    pub(super) fn params(&self) -> *const c_char {
        self.0.params_raw
    }

    fn indexes_repository(&self) -> bool {
        // SAFETY: The parser's strings live as long as the request, and the
        // argument lookup returns an allocation that the caller frees.
        unsafe {
            if self.0.params_raw.is_null() || !is(self.0.method, c"tools/call") {
                return false;
            }
            let tool =
                cbm_mcp_get_string_arg(self.0.params_raw, c"name".as_ptr());
            let found = is(tool, c"index_repository");
            libc::free(tool.cast());
            found
        }
    }
}

/// A cancelled index call usually means that the client's own deadline
/// passed, so its reply names the async form.
unsafe fn cancelled_message(message: *const c_char) -> &'static CStr {
    let request = unsafe { Request::parse(message) };
    if request.is_some_and(|request| request.indexes_repository()) {
        INDEX_CANCELLED
    } else {
        CANCELLED
    }
}

/// The JSON-RPC error for a cancelled request, in a malloc allocation.
pub(super) unsafe fn cancelled_response(
    message: *const c_char,
    id: i64,
    id_str: *const c_char,
) -> *mut c_char {
    let reason = unsafe { cancelled_message(message) }.to_bytes();
    let error = [
        format!("{{\"code\":{CANCELLED_CODE},\"message\":\"").as_bytes(),
        reason,
        b"\"}",
    ]
    .concat();
    let error = CString::new(error).expect("the reason is a C string");
    let response = NativeResponse {
        id,
        id_str,
        result_json: null(),
        error_json: ffi_output::c_str(&error),
        error_code: CANCELLED_CODE,
    };
    // SAFETY: Every string outlives the call.
    unsafe {
        ffi_output::written(&response, 1);
        cbm_jsonrpc_format_response(&response)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_frontend_is_cancellation_notification(
    message: *const c_char,
) -> bool {
    unsafe { Request::cancellation(message) }.is_some()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_frontend_cancellation_matches_request(
    message: *const c_char,
    active_id: i64,
    active_id_str: *const c_char,
) -> bool {
    // SAFETY: C lends both strings for the call.
    unsafe {
        Request::cancellation(message).is_some_and(|request| {
            cbm_mcp_cancel_request_matches(
                request.params(),
                active_id,
                active_id_str,
            )
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_frontend_cancelled_error_message(
    message: *const c_char,
) -> *const c_char {
    unsafe { cancelled_message(message) }.as_ptr()
}
