//! The durable reason a detached daemon could not start (#1828).
//!
//! A detached daemon has no stderr and no channel to the client that launched
//! it. It appends one tab-separated line to a log in the cache directory. The
//! runtime directory will not do, because a full /tmp is a common cause.

use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_void};
use std::fs::{File, symlink_metadata};
use std::io::{ErrorKind, Read};
use std::mem::{size_of, zeroed};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use super::{PATH_CAP, put, text};
use crate::ffi_output::{self, written};

const LOG_NAME: &CStr = c"cbm-daemon.start-failures.log";
const LOG_CAP: usize = 65536;
const COMPONENT_CAP: usize = 32;
const STAGE_CAP: usize = 32;
const FIELDS: usize = 8;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct StartFailure {
    recorded_at_s: u64,
    pid: u64,
    component: [u8; COMPONENT_CAP],
    stage: [u8; STAGE_CAP],
    errno: c_int,
    path: [u8; PATH_CAP],
}

/// cbm_daemon_ipc_listen_failure_t
#[repr(C)]
struct ListenFailure {
    stage: [u8; STAGE_CAP],
    errno: c_int,
    path: [u8; PATH_CAP],
}

const _: () = {
    assert!(size_of::<StartFailure>() == 4184);
    assert!(size_of::<ListenFailure>() == 4132);
};

unsafe extern "C" {
    fn cbm_resolve_cache_dir() -> *const c_char;
    fn cbm_errno_name(error: c_int) -> *const c_char;
    fn cbm_daemon_ipc_endpoint_runtime_dir(
        endpoint: *const c_void,
    ) -> *const c_char;
    fn cbm_daemon_ipc_listen_failure_detail(out: *mut ListenFailure) -> bool;
    fn cbm_daemon_ipc_private_directory_secure(path: *const c_char) -> bool;
    fn cbm_daemon_ipc_private_log_open(
        directory: *const c_char,
        name: *const c_char,
        rotate_cap: usize,
    ) -> *mut libc::FILE;
}

impl Default for StartFailure {
    fn default() -> Self {
        // SAFETY: Every field is valid when zeroed.
        unsafe { zeroed() }
    }
}

/// Read a field that `append` wrote as decimal digits.
fn number(field: &[u8]) -> u64 {
    field.iter().take_while(|byte| byte.is_ascii_digit()).fold(
        0u64,
        |value, byte| {
            value
                .saturating_mul(10)
                .saturating_add(u64::from(byte - b'0'))
        },
    )
}

impl StartFailure {
    /// Parse one line without its newline. Returns the runtime directory of
    /// the endpoint that failed, too.
    fn parse(line: &[u8]) -> Option<(&[u8], Self)> {
        let fields: Vec<_> =
            line.split(|byte| *byte == b'\t').take(FIELDS).collect();
        let &[version, time, pid, directory, component, stage, errno, path] =
            fields.as_slice()
        else {
            return None;
        };
        if version != b"v1" {
            return None;
        }
        let mut failure = Self {
            recorded_at_s: number(time),
            pid: number(pid),
            errno: number(errno) as c_int,
            ..Self::default()
        };
        put(&mut failure.component, component);
        put(&mut failure.stage, stage);
        put(&mut failure.path, path);
        Some((directory, failure))
    }

    /// The sentence that a waiting client shows.
    pub(super) fn describe(&self, log_directory: Option<&[u8]>) -> Vec<u8> {
        let what = [text(&self.stage), text(&self.component), b"startup"]
            .into_iter()
            .find(|name| !name.is_empty())
            .unwrap_or_default();
        let mut out =
            [b"CBM daemon failed to start: ", what, b" failed"].concat();
        if self.errno != 0 {
            // SAFETY: Both lookups return a C string that stays valid until
            // the next call on this thread.
            let (name, reason) = unsafe {
                (
                    CStr::from_ptr(cbm_errno_name(self.errno)),
                    CStr::from_ptr(libc::strerror(self.errno)),
                )
            };
            for part in
                [b" with ", name.to_bytes(), b" (", reason.to_bytes(), b")"]
            {
                out.extend_from_slice(part);
            }
        }
        let path = text(&self.path);
        if !path.is_empty() {
            out.extend_from_slice(b" at ");
            out.extend_from_slice(path);
        }
        match log_directory.filter(|logs| !logs.is_empty()) {
            Some(logs) => {
                out.extend_from_slice(b"; see ");
                out.extend_from_slice(logs);
                out.extend_from_slice(b"/cbm-daemon.log");
            }
            None => out.extend_from_slice(b"; see the daemon log"),
        }
        out
    }
}

pub(super) fn wall_clock_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// `<cache>/logs`, the owner-only directory of every daemon log.
pub(crate) fn log_directory() -> Option<CString> {
    // SAFETY: The resolver returns a stable C string or NULL.
    let cache = unsafe { cbm_resolve_cache_dir() };
    if cache.is_null() {
        return None;
    }
    let cache = unsafe { CStr::from_ptr(cache) }.to_bytes();
    if cache.is_empty() {
        return None;
    }
    CString::new([cache, b"/logs"].concat())
        .ok()
        .filter(|logs| logs.count_bytes() < PATH_CAP)
}

unsafe fn runtime_dir<'a>(endpoint: *const c_void) -> Option<&'a [u8]> {
    if endpoint.is_null() {
        return None;
    }
    // SAFETY: The endpoint owns the string and outlives the caller's use.
    unsafe {
        let directory = cbm_daemon_ipc_endpoint_runtime_dir(endpoint);
        (!directory.is_null())
            .then(|| CStr::from_ptr(directory).to_bytes())
            .filter(|directory| !directory.is_empty())
    }
}

/// Cut a field to a C buffer's capacity and keep the line format intact.
fn field(value: &[u8], capacity: usize) -> Vec<u8> {
    value
        .iter()
        .take(capacity - 1)
        .map(|byte| match byte {
            b'\t' | b'\n' | b'\r' => b'?',
            byte => *byte,
        })
        .collect()
}

fn append(logs: &CStr, runtime_dir: &[u8], component: &[u8]) -> bool {
    // SAFETY: Every field is valid when zeroed.
    let mut detail: ListenFailure = unsafe { zeroed() };
    if !unsafe { cbm_daemon_ipc_listen_failure_detail(&mut detail) } {
        detail = unsafe { zeroed() };
    }
    let line = [
        b"v1".to_vec(),
        wall_clock_s().to_string().into_bytes(),
        std::process::id().to_string().into_bytes(),
        field(runtime_dir, PATH_CAP),
        field(component, COMPONENT_CAP),
        field(text(&detail.stage), STAGE_CAP),
        detail.errno.to_string().into_bytes(),
        field(text(&detail.path), PATH_CAP),
    ]
    .join(&b'\t');
    // SAFETY: Both names are C strings, and the stream is closed once below.
    unsafe {
        let stream = cbm_daemon_ipc_private_log_open(
            logs.as_ptr(),
            LOG_NAME.as_ptr(),
            LOG_CAP,
        );
        if stream.is_null() {
            return false;
        }
        let wrote = write_line(stream, &line);
        libc::fclose(stream) == 0 && wrote
    }
}

/// Write and flush one log line.
pub(crate) unsafe fn write_line(stream: *mut libc::FILE, line: &[u8]) -> bool {
    let line = [line, b"\n"].concat();
    ffi_output::bytes(&line);
    // SAFETY: The caller owns the open stream.
    unsafe {
        libc::fwrite(line.as_ptr().cast(), 1, line.len(), stream) == line.len()
            && libc::fflush(stream) == 0
    }
}

/// Record this process's most recent listener failure under `component`.
pub(crate) unsafe fn record_current(
    endpoint: *const c_void,
    component: &CStr,
) -> bool {
    // SAFETY: The caller lends a live endpoint.
    let directory = unsafe { runtime_dir(endpoint) };
    log_directory()
        .zip(directory)
        .is_some_and(|(logs, directory)| {
            append(&logs, directory, component.to_bytes())
        })
}

/// `Ok(None)` means that no record matches. `Err` means that the directory or
/// the file is not private to this account.
fn read(
    logs: &CStr,
    endpoint_dir: &[u8],
    not_before_s: u64,
) -> Result<Option<StartFailure>, ()> {
    let name = [logs.to_bytes(), b"/", LOG_NAME.to_bytes()].concat();
    if name.len() >= PATH_CAP {
        return Err(());
    }
    let path = Path::new(OsStr::from_bytes(&name));
    let absent = |error: std::io::Error| match error.kind() {
        ErrorKind::NotFound => Ok(None),
        _ => Err(()),
    };
    let status = match symlink_metadata(path) {
        Ok(status) => status,
        Err(error) => return absent(error),
    };
    // The directory is the trust boundary, as it is for cbm-daemon.log.
    if !status.is_file()
        || status.uid() != unsafe { libc::geteuid() }
        || status.nlink() != 1
        || !unsafe { cbm_daemon_ipc_private_directory_secure(logs.as_ptr()) }
    {
        return Err(());
    }
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) => return absent(error),
    };
    let mut content = Vec::new();
    file.take(LOG_CAP as u64)
        .read_to_end(&mut content)
        .map_err(|_| ())?;
    // The log is text, so a NUL ends it. A line without a newline is still
    // being written. The last match is the newest.
    let content = content.split(|byte| *byte == 0).next().unwrap_or_default();
    Ok(content
        .split_inclusive(|byte| *byte == b'\n')
        .filter_map(|line| StartFailure::parse(line.strip_suffix(b"\n")?))
        .rfind(|(directory, failure)| {
            *directory == endpoint_dir && failure.recorded_at_s >= not_before_s
        })
        .map(|(_, failure)| failure))
}

pub(super) unsafe fn read_current(
    endpoint: *const c_void,
    not_before_s: u64,
    out: *mut StartFailure,
) -> c_int {
    let Some(logs) = log_directory() else {
        return -1;
    };
    unsafe {
        cbm_daemon_bootstrap_start_failure_read(
            logs.as_ptr(),
            endpoint,
            not_before_s,
            out,
        )
    }
}

unsafe fn nonempty<'a>(value: *const c_char) -> Option<&'a CStr> {
    // SAFETY: C lends a string for the exported call, or NULL.
    (!value.is_null())
        .then(|| unsafe { CStr::from_ptr(value) })
        .filter(|value| !value.is_empty())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_bootstrap_log_directory(
    out: *mut c_char,
    capacity: usize,
) -> bool {
    if out.is_null() || capacity == 0 {
        return false;
    }
    let logs = log_directory().filter(|logs| logs.count_bytes() < capacity);
    // SAFETY: C supplies `capacity` writable bytes.
    let length = logs.as_ref().map_or(0, |logs| logs.count_bytes());
    let buffer = unsafe {
        out.write_bytes(0, length + 1);
        std::slice::from_raw_parts_mut(out.cast::<u8>(), length + 1)
    };
    put(buffer, logs.as_deref().map_or(&[], CStr::to_bytes));
    logs.is_some()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_bootstrap_start_failure_record(
    logs: *const c_char,
    endpoint: *const c_void,
    component: *const c_char,
) -> bool {
    // SAFETY: C lends both strings and the endpoint for the call.
    let (logs, directory, component) =
        unsafe { (nonempty(logs), runtime_dir(endpoint), nonempty(component)) };
    match (logs, directory, component) {
        (Some(logs), Some(directory), Some(component)) => {
            append(logs, directory, component.to_bytes())
        }
        _ => false,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_bootstrap_start_failure_read(
    logs: *const c_char,
    endpoint: *const c_void,
    not_before_s: u64,
    out: *mut StartFailure,
) -> c_int {
    if out.is_null() {
        return -1;
    }
    // SAFETY: C lends the inputs and writable space for one record.
    let (logs, directory) = unsafe { (nonempty(logs), runtime_dir(endpoint)) };
    let found = match logs.zip(directory) {
        Some((logs, directory)) => read(logs, directory, not_before_s),
        None => Err(()),
    };
    unsafe {
        out.write(found.ok().flatten().unwrap_or_default());
        written(out, 1);
    }
    match found {
        Ok(Some(_)) => 1,
        Ok(None) => 0,
        Err(()) => -1,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_bootstrap_start_failure_format(
    failure: *const StartFailure,
    logs: *const c_char,
    out: *mut c_char,
    capacity: usize,
) {
    if out.is_null() || capacity == 0 {
        return;
    }
    // SAFETY: C lends the record and directory, and `capacity` writable bytes.
    unsafe {
        let message = failure.as_ref().map_or_else(Vec::new, |failure| {
            failure.describe(nonempty(logs).map(CStr::to_bytes))
        });
        let length = message.len().min(capacity - 1);
        out.write_bytes(0, length + 1);
        put(
            std::slice::from_raw_parts_mut(out.cast(), length + 1),
            &message,
        );
    }
}

#[cfg(all(unix, test, feature = "c-backend"))]
#[path = "failure_test.rs"]
mod failure_test;
