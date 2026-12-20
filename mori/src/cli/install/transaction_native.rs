//! The removal transaction backed by the activation transaction exports.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::Write;
use std::ptr::{null, null_mut};

use super::Transaction;

unsafe extern "C" {
    fn cbm_activation_transaction_stage_removal(
        target: *const c_char,
        out: *mut *mut c_void,
    ) -> c_int;
    fn cbm_activation_transaction_commit(
        transaction: *mut c_void,
        validator: *const c_void,
        context: *mut c_void,
    ) -> c_int;
    fn cbm_activation_transaction_finalize(transaction: *mut c_void) -> c_int;
    fn cbm_activation_transaction_close(transaction: *mut *mut c_void) -> c_int;
    fn cbm_activation_transaction_deferred_path(
        transaction: *const c_void,
    ) -> *const c_char;
    fn cbm_activation_transaction_status_message(status: c_int)
    -> *const c_char;
    fn cbm_log(level: c_int, message: *const c_char, ...);
}

pub(in crate::install) struct Removal(*mut c_void);

impl Removal {
    /// Stage removal of `target`. A refusal returns its status message.
    pub(in crate::install) fn stage(target: &CStr) -> Result<Self, String> {
        let mut removal = Self(null_mut());
        // SAFETY: `target` is NUL terminated and the out pointer is valid.
        let status = unsafe {
            cbm_activation_transaction_stage_removal(
                target.as_ptr(),
                &mut removal.0,
            )
        };
        if status == super::OK && !removal.0.is_null() {
            return Ok(removal);
        }
        // SAFETY: the export returns a static NUL-terminated message.
        let message = unsafe {
            CStr::from_ptr(cbm_activation_transaction_status_message(status))
        };
        // A refused stage can still hand back recovery state; release it.
        removal.close();
        Err(message.to_string_lossy().into_owned())
    }
}

impl Transaction for Removal {
    fn commit(&mut self) -> i32 {
        // SAFETY: the handle came from stage and stays open until close.
        unsafe { cbm_activation_transaction_commit(self.0, null(), null_mut()) }
    }

    fn finalize(&mut self) -> i32 {
        // SAFETY: the handle came from stage and stays open until close.
        unsafe { cbm_activation_transaction_finalize(self.0) }
    }

    fn deferred_path(&self) -> Option<String> {
        // SAFETY: the export returns NULL or a string owned by the handle.
        let path = unsafe { cbm_activation_transaction_deferred_path(self.0) };
        if path.is_null() {
            return None;
        }
        // SAFETY: a non-null result is NUL terminated and outlives this call.
        Some(
            unsafe { CStr::from_ptr(path) }
                .to_string_lossy()
                .into_owned(),
        )
    }

    fn close(&mut self) -> i32 {
        if self.0.is_null() {
            return super::OK;
        }
        // SAFETY: close frees the handle and clears it only on success.
        unsafe { cbm_activation_transaction_close(&mut self.0) }
    }
}

pub(in crate::install) fn log_deferred(path: &str) {
    let Ok(path) = std::ffi::CString::new(path) else {
        return;
    };
    // SAFETY: every variadic argument is a NUL-terminated string and the
    // list ends with NULL, as cbm_log requires.
    unsafe {
        cbm_log(
            2,
            c"cli.activation_backup_cleanup_deferred".as_ptr(),
            c"path".as_ptr(),
            path.as_ptr(),
            null::<c_char>(),
        );
    }
}

pub(in crate::install) fn fail_stop(component: &str) -> ! {
    let component = std::ffi::CString::new(component).unwrap_or_default();
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    // SAFETY: the log arguments are NUL-terminated strings ending with NULL.
    // fflush(NULL) flushes C streams and _exit skips every exit handler.
    unsafe {
        cbm_log(
            3,
            c"coordination.cleanup_timeout".as_ptr(),
            c"component".as_ptr(),
            component.as_ptr(),
            c"action".as_ptr(),
            c"process_exit".as_ptr(),
            null::<c_char>(),
        );
        libc::fflush(null_mut());
        libc::_exit(1)
    }
}
