//! Thin-client side: each helper performs one bounded runtime exchange.

use std::ffi::{CStr, c_char, c_int};
use std::ptr;

use super::native::*;
use super::state::NO_TOKEN;
use super::wire;

pub(super) const TRANSPORT_ERROR: c_int = 0;
pub(super) const OK: c_int = 1;
pub(super) const UNAVAILABLE: c_int = 3;
pub(super) const REJECTED: c_int = 4;
pub(super) const HANDLER_ERROR: c_int = 5;
pub(super) const CANCELLED: c_int = 6;

/// A reply from the runtime. It owns the malloc'd bytes.
struct Response {
    bytes: *mut u8,
    length: u32,
}

impl Response {
    fn is_empty(&self) -> bool {
        self.bytes.is_null() && self.length == 0
    }

    /// Text users get one NUL after the reply, which its length leaves out.
    fn terminated(mut self) -> Option<Self> {
        if !self.bytes.is_null() {
            let length = self.length as usize;
            // SAFETY: self owns a malloc'd block of `length` bytes. It keeps
            // the old block when realloc fails.
            unsafe {
                let grown =
                    libc::realloc(self.bytes.cast(), length + 1).cast::<u8>();
                if grown.is_null() {
                    return None;
                }
                grown.add(length).write(0);
                self.bytes = grown;
            }
        }
        Some(self)
    }
}

impl Drop for Response {
    fn drop(&mut self) {
        // SAFETY: self owns the block, or it is null.
        unsafe { libc::free(self.bytes.cast()) };
    }
}

/// Send one request, tagged when the caller reserved a token for it.
///
/// # Safety
/// `client` is a live runtime client. `sent` is null or writable.
unsafe fn exchange(
    client: *mut Client,
    token: u64,
    request: &[u8],
    sent: *mut bool,
    timeout_ms: u32,
) -> Result<Response, c_int> {
    let mut response = Response {
        bytes: ptr::null_mut(),
        length: 0,
    };
    crate::ffi_output::bytes(request);
    let data = request.as_ptr().cast();
    // The encoders keep a request within one frame.
    let length = request.len() as u32;
    // SAFETY: the request outlives the call, and the runtime stores an owned
    // malloc'd reply in the outputs.
    let status = unsafe {
        if token == NO_TOKEN {
            cbm_daemon_runtime_client_application_request(
                client,
                data,
                length,
                &mut response.bytes,
                &mut response.length,
                timeout_ms,
            )
        } else {
            cbm_daemon_runtime_client_application_request_tagged(
                client,
                token,
                data,
                length,
                &mut response.bytes,
                &mut response.length,
                sent,
                timeout_ms,
            )
        }
    };
    if status == OK {
        Ok(response)
    } else {
        Err(status)
    }
}

/// Send a request that has no reply.
///
/// # Safety
/// `client` is null or a live runtime client.
unsafe fn send(
    client: *mut Client,
    request: Option<&[u8]>,
    timeout_ms: u32,
) -> c_int {
    let Some(request) = request.filter(|_| !client.is_null()) else {
        return REJECTED;
    };
    // SAFETY: the client is live, and no token asks for the sent flag.
    match unsafe {
        exchange(client, NO_TOKEN, request, ptr::null_mut(), timeout_ms)
    } {
        Ok(response) if response.is_empty() => OK,
        Ok(_) => HANDLER_ERROR,
        Err(status) => status,
    }
}

/// Where a helper stores its reply. Each pointer is null or writable.
struct Outputs {
    response: *mut *mut u8,
    length: *mut u32,
    sent: *mut bool,
}

/// Send a request and hand its reply to the caller.
///
/// # Safety
/// `client` is null or a live runtime client, and `outputs` are its caller's.
unsafe fn ask(
    client: *mut Client,
    token: u64,
    request: Option<Vec<u8>>,
    outputs: Outputs,
    timeout_ms: u32,
) -> c_int {
    let Some(request) = request.filter(|_| !client.is_null()) else {
        return REJECTED;
    };
    // SAFETY: the caller vouches for the client and the outputs.
    unsafe {
        if let Some(out) = outputs.response.as_mut() {
            *out = ptr::null_mut();
        }
        if let Some(out) = outputs.length.as_mut() {
            *out = 0;
        }
        if let Some(out) = outputs.sent.as_mut() {
            *out = false;
        }
        let response =
            match exchange(client, token, &request, outputs.sent, timeout_ms) {
                Ok(response) => response.terminated(),
                Err(status) => return status,
            };
        let Some(mut response) = response else {
            return TRANSPORT_ERROR;
        };
        if let Some(out) = outputs.length.as_mut() {
            *out = response.length;
        }
        if let Some(out) = outputs.response.as_mut() {
            *out = std::mem::replace(&mut response.bytes, ptr::null_mut());
        }
        OK
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_client_set_context(
    client: *mut Client,
    root: *const c_char,
    allowed: *const c_char,
    profile: c_int,
    event: *const c_char,
    dialect: *const c_char,
    timeout_ms: u32,
) -> c_int {
    // SAFETY: C lends null or live strings and its client for this call.
    unsafe {
        let request = borrow(root)
            .filter(|root| !root.is_empty())
            .filter(|_| cbm_hook_augment_invocation_supported(event, dialect))
            .and_then(|root| {
                wire::encode_context(
                    root,
                    borrow(allowed),
                    profile,
                    borrow(event),
                    borrow(dialect),
                )
            });
        send(client, request.as_deref(), timeout_ms)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_client_set_ui_config(
    client: *mut Client,
    mask: u8,
    enabled: bool,
    port: c_int,
    timeout_ms: u32,
) -> c_int {
    let request = wire::encode_ui_config(mask, enabled, port);
    // SAFETY: C lends its client for this call.
    unsafe {
        send(
            client,
            request.as_ref().map(<[u8; _]>::as_slice),
            timeout_ms,
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_client_ui_readiness_proof(
    client: *mut Client,
    challenge: *const u8,
    proof_out: *mut u8,
    timeout_ms: u32,
) -> c_int {
    if client.is_null() || challenge.is_null() || proof_out.is_null() {
        return REJECTED;
    }
    // SAFETY: C lends one digest for the challenge and one for the proof.
    unsafe {
        cbm_secure_zero(proof_out.cast(), wire::DIGEST_LEN);
        let request = wire::encode_readiness(&*challenge.cast());
        let response = match exchange(
            client,
            NO_TOKEN,
            &request,
            ptr::null_mut(),
            timeout_ms,
        ) {
            Ok(response) => response,
            Err(status) => return status,
        };
        if response.bytes.is_null() {
            return HANDLER_ERROR;
        }
        let length = response.length as usize;
        let complete = length == wire::DIGEST_LEN;
        if complete {
            ptr::copy_nonoverlapping(response.bytes, proof_out, length);
        }
        cbm_secure_zero(response.bytes.cast(), length);
        if complete { OK } else { HANDLER_ERROR }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_client_mcp(
    client: *mut Client,
    message: *const c_char,
    response: *mut *mut u8,
    length: *mut u32,
    timeout_ms: u32,
) -> c_int {
    let outputs = Outputs {
        response,
        length,
        sent: ptr::null_mut(),
    };
    // SAFETY: C lends its client, the message and the outputs for this call.
    unsafe {
        let request =
            borrow(message).and_then(|text| wire::encode_text(wire::MCP, text));
        ask(client, NO_TOKEN, request, outputs, timeout_ms)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_client_mcp_tagged(
    client: *mut Client,
    token: u64,
    message: *const c_char,
    response: *mut *mut u8,
    length: *mut u32,
    sent: *mut bool,
    timeout_ms: u32,
) -> c_int {
    let outputs = Outputs {
        response,
        length,
        sent,
    };
    // SAFETY: C lends its client, the message and the outputs for this call.
    unsafe {
        let request =
            borrow(message).and_then(|text| wire::encode_text(wire::MCP, text));
        ask(client, token, request, outputs, timeout_ms)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_client_tool(
    client: *mut Client,
    tool: *const c_char,
    args: *const c_char,
    response: *mut *mut u8,
    length: *mut u32,
    timeout_ms: u32,
) -> c_int {
    let outputs = Outputs {
        response,
        length,
        sent: ptr::null_mut(),
    };
    // SAFETY: C lends its client, the strings and the outputs for this call.
    unsafe {
        let request = borrow(tool).zip(borrow(args)).and_then(
            |(tool, args): (&CStr, &CStr)| wire::encode_tool(tool, args),
        );
        ask(client, NO_TOKEN, request, outputs, timeout_ms)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_client_hook_augment(
    client: *mut Client,
    input: *const c_char,
    response: *mut *mut u8,
    length: *mut u32,
    timeout_ms: u32,
) -> c_int {
    let outputs = Outputs {
        response,
        length,
        sent: ptr::null_mut(),
    };
    // SAFETY: C lends its client, the input and the outputs for this call.
    unsafe {
        let request = borrow(input)
            .and_then(|text| wire::encode_text(wire::HOOK_AUGMENT, text));
        ask(client, NO_TOKEN, request, outputs, timeout_ms)
    }
}
