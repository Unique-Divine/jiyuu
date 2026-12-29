//! The daemon's operation log. A detached daemon has no stderr.

use std::ffi::{CStr, CString, c_char, c_int};
use std::ptr::{null, null_mut};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::daemon_bootstrap::{log_directory, write_line};
use crate::ffi_output;

const LOG_CAP: usize = 5 * 1024 * 1024;
const PATH_CAP: usize = 4096;

// CBMLogLevel
pub(super) const INFO: c_int = 1;
pub(super) const WARN: c_int = 2;
pub(super) const ERROR: c_int = 3;

unsafe extern "C" {
    fn cbm_log(level: c_int, message: *const c_char, ...);
    fn cbm_log_set_sink(sink: Option<unsafe extern "C" fn(*const c_char)>);
    fn cbm_ui_log_init();
    fn cbm_ui_log_append(line: *const c_char);
    fn cbm_ui_log_close();
    fn cbm_daemon_ipc_private_log_open(
        directory: *const c_char,
        name: *const c_char,
        rotate_cap: usize,
    ) -> *mut libc::FILE;
}

struct Stream(*mut libc::FILE);

// SAFETY: Only the holder of the FILE mutex uses the stream.
unsafe impl Send for Stream {}

static FILE: Mutex<Option<Stream>> = Mutex::new(None);

fn file() -> MutexGuard<'static, Option<Stream>> {
    FILE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Write one structured record with up to six fields.
pub(super) fn log(level: c_int, message: &CStr, fields: &[(&CStr, &CStr)]) {
    // The C function stops at the first NULL key, so unused slots end the list.
    let mut slots = [null::<c_char>(); 13];
    for (slot, value) in slots[..12]
        .iter_mut()
        .zip(fields.iter().flat_map(|(key, value)| [key, value]))
    {
        *slot = ffi_output::c_str(value);
    }
    debug_assert!(fields.len() <= 6);
    let [a, b, c, d, e, f, g, h, i, j, k, l, end] = slots;
    // SAFETY: Every argument is a live C string or NULL, and the last is NULL.
    unsafe {
        cbm_log(
            level,
            message.as_ptr(),
            a,
            b,
            c,
            d,
            e,
            f,
            g,
            h,
            i,
            j,
            k,
            l,
            end,
        );
    }
}

/// Flush every record, because the process can end without a normal exit.
unsafe extern "C" fn sink(line: *const c_char) {
    // SAFETY: The logger lends one C string or NULL.
    unsafe {
        cbm_ui_log_append(line);
        if let Some(Stream(stream)) = &*file() {
            let line = if line.is_null() {
                &[]
            } else {
                CStr::from_ptr(line).to_bytes()
            };
            write_line(*stream, line);
        }
    }
}

/// Open the log and take over the process's log lines. Returns the path of
/// the conflict log beside it.
pub(super) fn open() -> Option<CString> {
    unsafe { cbm_ui_log_init() };
    let logs = log_directory()?;
    let conflicts =
        CString::new([logs.to_bytes(), b"/daemon-conflicts.ndjson"].concat())
            .ok()
            .filter(|path| path.count_bytes() < PATH_CAP)?;
    // SAFETY: Both names are C strings.
    let stream = unsafe {
        cbm_daemon_ipc_private_log_open(
            logs.as_ptr(),
            c"cbm-daemon.log".as_ptr(),
            LOG_CAP,
        )
    };
    if stream.is_null() {
        return None;
    }
    *file() = Some(Stream(stream));
    unsafe { cbm_log_set_sink(Some(sink)) };
    Some(conflicts)
}

pub(super) fn is_open() -> bool {
    file().is_some()
}

pub(super) fn close() {
    unsafe {
        cbm_log_set_sink(None);
        cbm_ui_log_close();
    }
    let stream = file().take().map_or(null_mut(), |Stream(stream)| stream);
    if !stream.is_null() {
        // SAFETY: Taking the stream made this its only owner.
        unsafe { libc::fclose(stream) };
    }
}
