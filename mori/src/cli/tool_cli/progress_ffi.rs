//! C ABI for the progress sink and process output controls.

use super::cli_output::{CONFLICT, OutputFlags, compact, diagnostic_level};
use super::progress::{self, Progress};
use libc::FILE;
use std::ffi::{CStr, c_char, c_int};
use std::io::{self, Write};
use std::sync::Mutex;

unsafe extern "C" {
    fn cbm_log_get_level() -> c_int;
    fn cbm_log_set_level(level: c_int);
    fn cbm_log_set_sink(sink: Option<unsafe extern "C" fn(*const c_char)>);
    #[cfg(all(
        target_os = "macos",
        any(feature = "c-backend", not(feature = "native-engine-test-seams"))
    ))]
    static mut __stdinp: *mut FILE;
    #[cfg(target_os = "macos")]
    static mut __stdoutp: *mut FILE;
    #[cfg(target_os = "macos")]
    static mut __stderrp: *mut FILE;
    #[cfg(all(
        unix,
        not(target_os = "macos"),
        any(feature = "c-backend", not(feature = "native-engine-test-seams"))
    ))]
    static mut stdin: *mut FILE;
    #[cfg(all(unix, not(target_os = "macos")))]
    static mut stdout: *mut FILE;
    #[cfg(all(unix, not(target_os = "macos")))]
    static mut stderr: *mut FILE;
    #[cfg(windows)]
    fn __acrt_iob_func(index: u32) -> *mut FILE;
}

fn stream(out: *mut FILE) -> Stream {
    if !out.is_null() {
        return Stream(out);
    }
    // SAFETY: the CRT supplies the process standard error stream.
    unsafe {
        #[cfg(target_os = "macos")]
        let out = __stderrp;
        #[cfg(all(unix, not(target_os = "macos")))]
        let out = stderr;
        #[cfg(windows)]
        let out = __acrt_iob_func(2);
        Stream(out)
    }
}

pub(super) struct Stream(*mut FILE);

pub(super) fn stdout_stream() -> Stream {
    // SAFETY: the CRT supplies the process standard output stream.
    unsafe {
        #[cfg(target_os = "macos")]
        let out = __stdoutp;
        #[cfg(all(unix, not(target_os = "macos")))]
        let out = stdout;
        #[cfg(windows)]
        let out = __acrt_iob_func(1);
        Stream(out)
    }
}
#[cfg(any(feature = "c-backend", not(feature = "native-engine-test-seams")))]
pub(super) fn stderr_stream() -> Stream {
    stream(std::ptr::null_mut())
}

#[cfg(any(feature = "c-backend", not(feature = "native-engine-test-seams")))]
pub(super) fn stdin_pointer() -> *mut FILE {
    // SAFETY: the CRT supplies the process standard input stream.
    unsafe {
        #[cfg(target_os = "macos")]
        let input = __stdinp;
        #[cfg(all(unix, not(target_os = "macos")))]
        let input = stdin;
        #[cfg(windows)]
        let input = __acrt_iob_func(0);
        input
    }
}

#[cfg(any(feature = "c-backend", not(feature = "native-engine-test-seams")))]
impl Stream {
    pub(super) fn pointer(&self) -> *mut FILE {
        self.0
    }
}

// SAFETY: C guarantees the stream remains live until fini and the sink lock
// serializes every access to the stored stream.
unsafe impl Send for Stream {}
impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // SAFETY: the ABI caller supplies a live C stream; buf covers its length.
        crate::ffi_output::bytes(buf);
        let n =
            unsafe { libc::fwrite(buf.as_ptr().cast(), 1, buf.len(), self.0) };
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        // SAFETY: the ABI caller supplies a live C stream.
        if unsafe { libc::fflush(self.0) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

struct Sink {
    out: Stream,
    progress: Progress,
    previous_level: c_int,
}
static SINK: Mutex<Option<Sink>> = Mutex::new(None);

#[unsafe(no_mangle)]
pub extern "C" fn cbm_cli_progress_enabled(
    requested: bool,
    quiet: bool,
    tty: bool,
) -> bool {
    progress::enabled(requested, quiet, tty)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_cli_progress_start(
    out: *mut FILE,
    name: *const c_char,
) {
    // SAFETY: non-null names are NUL-terminated strings supplied by C.
    let name = if name.is_null() {
        b""
    } else {
        unsafe { CStr::from_ptr(name) }.to_bytes()
    };
    let mut out = stream(out);
    let _ = writeln!(out, "Running {} locally...", progress::tool_name(name));
    let _ = out.flush();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_cli_progress_finish(
    out: *mut FILE,
    name: *const c_char,
    success: bool,
    elapsed: u64,
) {
    // SAFETY: non-null names are NUL-terminated strings supplied by C.
    let name = if name.is_null() {
        b""
    } else {
        unsafe { CStr::from_ptr(name) }.to_bytes()
    };
    let mut out = stream(out);
    let _ = writeln!(
        out,
        "{} {} ({elapsed} ms)",
        if success { "Completed" } else { "Failed" },
        progress::tool_name(name)
    );
    let _ = out.flush();
}

#[unsafe(no_mangle)]
pub extern "C" fn cbm_progress_sink_init(out: *mut FILE) {
    let mut state = SINK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: logger getters/setters are process-global functions and the
    // callback remains valid for the process lifetime.
    unsafe {
        let previous_level = cbm_log_get_level();
        *state = Some(Sink {
            out: stream(out),
            progress: Progress::new(previous_level <= 1),
            previous_level,
        });
        if previous_level > 1 {
            cbm_log_set_level(1);
        }
        cbm_log_set_sink(Some(cbm_progress_sink_fn));
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cbm_progress_sink_fini() {
    let mut state = SINK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: the logger permits clearing the sink and setting its level.
    unsafe {
        cbm_log_set_sink(None);
    }
    if let Some(mut sink) = state.take() {
        sink.progress.finish(&mut sink.out);
        if sink.previous_level > 1 {
            // SAFETY: previous_level came from the logger.
            unsafe {
                cbm_log_set_level(sink.previous_level);
            }
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_progress_sink_fn(line: *const c_char) {
    if line.is_null() {
        return;
    }
    let mut state = SINK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(sink) = state.as_mut() {
        // SAFETY: the logger supplies a live NUL-terminated line.
        sink.progress
            .render(unsafe { CStr::from_ptr(line) }.to_bytes(), &mut sink.out);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_cli_output_flags_parse(
    argc: *mut c_int,
    argv: *mut *mut c_char,
    flags: *mut OutputFlags,
    error: *mut c_char,
    error_size: usize,
) -> bool {
    if argc.is_null() || argv.is_null() || flags.is_null() {
        return false;
    }
    // SAFETY: the caller supplies writable argc, flags and argv slots and a
    // writable error buffer when non-null and nonempty.
    unsafe {
        *flags = OutputFlags::default();
        if !error.is_null() && error_size > 0 {
            *error = 0;
            crate::ffi_output::written(error, 1);
        }
        let args = std::slice::from_raw_parts_mut(argv, (*argc).max(0) as usize);
        let (count, parsed) = compact(args);
        *argc = count;
        *flags = parsed;
        crate::ffi_output::written(argc, 1);
        crate::ffi_output::written(flags, 1);
        crate::ffi_output::written(argv, count as usize);
        if (*flags).conflict() {
            let message = CONFLICT;
            if !error.is_null() && error_size > 0 {
                let count = message.len().min(error_size - 1);
                std::ptr::copy_nonoverlapping(
                    message.as_ptr().cast(),
                    error,
                    count,
                );
                *error.add(count) = 0;
                crate::ffi_output::written(error, count + 1);
            }
            return false;
        }
    }
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn cbm_cli_diagnostics_configure(quiet: bool, verbose: bool) {
    // SAFETY: the logger permits reading and setting its process-wide level.
    unsafe {
        let level = cbm_log_get_level();
        let desired = diagnostic_level(level, quiet, verbose);
        if desired != level {
            cbm_log_set_level(desired);
        }
    }
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "progress_ffi_test.rs"]
mod tests;
