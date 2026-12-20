//! The removal transaction the uninstall command runs.

use std::ffi::{CStr, c_char, c_int};
use std::io::Write;
use std::ptr::{null, null_mut};

use super::Transaction;
use crate::activation_transaction::{self, Status};

unsafe extern "C" {
    fn cbm_log(level: c_int, message: *const c_char, ...);
}

/// Holds the transaction until a close succeeds.
pub(in crate::install) struct Removal(
    Option<activation_transaction::Transaction>,
);

impl Removal {
    /// Stage removal of `target`. A refusal returns its status message.
    pub(in crate::install) fn stage(target: &CStr) -> Result<Self, String> {
        activation_transaction::Transaction::stage_removal(target)
            .map(|transaction| Self(Some(transaction)))
            .map_err(|status| status.describe().to_owned())
    }

    fn run(
        &mut self,
        step: impl FnOnce(
            &mut activation_transaction::Transaction,
        ) -> Result<Status, Status>,
    ) -> i32 {
        match self.0.as_mut().map_or(Err(Status::InvalidArgument), step) {
            Ok(status) | Err(status) => status as i32,
        }
    }
}

impl Transaction for Removal {
    fn commit(&mut self) -> i32 {
        self.run(|transaction| transaction.commit().map(|()| Status::Ok))
    }

    fn finalize(&mut self) -> i32 {
        self.run(activation_transaction::Transaction::finalize)
    }

    fn deferred_path(&self) -> Option<String> {
        let path = self.0.as_ref()?.deferred_path()?;
        Some(path.to_string_lossy().into_owned())
    }

    fn close(&mut self) -> i32 {
        let Some(transaction) = self.0.as_mut() else {
            return super::OK;
        };
        if let Err(status) = transaction.close() {
            return status as i32;
        }
        self.0 = None;
        super::OK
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
