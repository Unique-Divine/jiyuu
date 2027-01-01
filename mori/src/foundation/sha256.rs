//! The C hash, which uses the CPU's SHA instructions. Every process hashes its
//! own image at startup, and every build hashes all of its source files.

use crate::ffi_output;
use std::ffi::c_void;

/// `cbm_sha256_ctx`.
#[repr(C)]
pub(crate) struct Sha256 {
    state: [u32; 8],
    bits: u64,
    buffer: [u8; 64],
    used: usize,
    schedule: [u32; 64],
}

unsafe extern "C" {
    fn cbm_sha256_init(context: *mut Sha256);
    fn cbm_sha256_update(context: *mut Sha256, data: *const c_void, len: usize);
    fn cbm_sha256_final(context: *mut Sha256, out: *mut u8);
}

impl Sha256 {
    pub(crate) fn new() -> Self {
        let mut context = Self {
            state: [0; 8],
            bits: 0,
            buffer: [0; 64],
            used: 0,
            schedule: [0; 64],
        };
        // SAFETY: the context has the C layout, and init sets it up.
        unsafe { cbm_sha256_init(&mut context) };
        context
    }

    pub(crate) fn update(&mut self, bytes: &[u8]) {
        ffi_output::bytes(bytes);
        // SAFETY: the context is initialized and the bytes are live.
        unsafe { cbm_sha256_update(self, bytes.as_ptr().cast(), bytes.len()) }
    }

    /// The digest as 64 lowercase hexadecimal characters.
    pub(crate) fn hex(mut self) -> String {
        let mut digest = [0u8; 32];
        // SAFETY: the context is initialized and the digest holds 32 bytes.
        unsafe { cbm_sha256_final(&mut self, digest.as_mut_ptr()) };
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}
