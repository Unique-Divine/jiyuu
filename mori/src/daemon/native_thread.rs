//! Threads that C code runs on. The C wrapper applies the stack size that the
//! deep C paths need.

use std::ffi::{c_int, c_void};

pub(crate) type ThreadFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;

/// cbm_thread_t on Unix.
#[repr(C)]
pub(crate) struct NativeThread(libc::pthread_t);

unsafe extern "C" {
    fn cbm_thread_create(
        thread: *mut NativeThread,
        stack_size: usize,
        run: ThreadFn,
        context: *mut c_void,
    ) -> c_int;
    fn cbm_thread_join(thread: *mut NativeThread) -> c_int;
}

impl NativeThread {
    /// # Safety
    /// `run` must be sound to call with `context` until the thread is joined.
    pub(crate) unsafe fn start(
        run: ThreadFn,
        context: *mut c_void,
    ) -> Result<Self, c_int> {
        // SAFETY: Every bit pattern is a valid handle before creation.
        let mut thread = unsafe { std::mem::zeroed() };
        match unsafe { cbm_thread_create(&mut thread, 0, run, context) } {
            0 => Ok(thread),
            error => Err(error),
        }
    }

    /// False means that the thread may still be running.
    pub(crate) fn join(&mut self) -> bool {
        // SAFETY: start created this handle. Callers drop it once joined.
        unsafe { cbm_thread_join(crate::ffi_output::lend_mut(self)) == 0 }
    }
}
