//! Thin hook frontend and cache-scoped admission notices.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::Write;
use std::ptr;

use serde::de::{Deserializer, MapAccess, Visitor};
use serde_json::Value;

use super::ffi::Stream;

unsafe extern "C" {
    fn cbm_hook_augment_read_stdin() -> *mut c_char;
    fn cbm_hook_path_is_abs(path: *const c_char) -> bool;
    fn cbm_rust_set_client_context(
        client: *mut c_void,
        preferred: *const c_char,
        profile: c_int,
        event: *const c_char,
        dialect: *const c_char,
        timeout: u32,
    ) -> bool;
    fn cbm_daemon_application_client_hook_augment(
        client: *mut c_void,
        input: *const c_char,
        response: *mut *mut u8,
        length: *mut u32,
        timeout: u32,
    ) -> c_int;
    fn cbm_entry_free(memory: *mut c_void);
    fn cbm_resolve_cache_dir() -> *const c_char;
    fn cbm_now_ms() -> u64;
    fn cbm_fopen(path: *const c_char, mode: *const c_char) -> *mut libc::FILE;
    fn cbm_hook_admission_notice(
        reason: c_int,
        dialect: *const c_char,
    ) -> *const c_char;
    fn cbm_runtime_settings_init(cache: *const c_char) -> bool;
    fn cbm_hook_augment_input_is_noop_for(
        input: *const c_char,
        event: *const c_char,
        dialect: *const c_char,
    ) -> bool;
    fn cbm_hook_augment_prefetch_stdin(input: *mut c_char);
    #[cfg(unix)]
    fn cbm_hook_augment_arm_deadline();
}

struct Cwd;
impl<'de> Visitor<'de> for Cwd {
    type Value = Option<String>;

    fn expecting(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str("a hook JSON object")
    }

    fn visit_map<M: MapAccess<'de>>(
        self,
        mut map: M,
    ) -> Result<Self::Value, M::Error> {
        let mut found = false;
        let mut cwd = None;
        while let Some(key) = map.next_key::<String>()? {
            if !found && key == "cwd" {
                found = true;
                if let Value::String(value) = map.next_value()? {
                    cwd = Some(value);
                }
            } else {
                map.next_value::<serde::de::IgnoredAny>()?;
            }
        }
        Ok(cwd)
    }
}

fn hook_cwd(input: &[u8]) -> Option<CString> {
    let mut deserializer = serde_json::Deserializer::from_slice(input);
    let cwd = deserializer.deserialize_map(Cwd).ok()??;
    deserializer.end().ok()?;
    let cwd =
        CString::new(cwd.as_bytes().split(|&byte| byte == 0).next()?).ok()?;
    // SAFETY: the native path predicate borrows the live C string.
    unsafe { cbm_hook_path_is_abs(cwd.as_ptr()) }.then_some(cwd)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_prepare_hook(
    event: *const c_char,
    dialect: *const c_char,
) -> bool {
    // SAFETY: forced event and dialect are native borrowed C strings or NULL.
    unsafe {
        #[cfg(unix)]
        cbm_hook_augment_arm_deadline();
        if event.is_null() || CStr::from_ptr(event) == c"PostToolUse" {
            let input = cbm_hook_augment_read_stdin();
            if input.is_null() {
                return false;
            }
            if cbm_hook_augment_input_is_noop_for(input, event, dialect) {
                cbm_entry_free(input.cast());
                return false;
            }
            // The downstream hook reader takes ownership of the prefetched input.
            cbm_hook_augment_prefetch_stdin(input);
        }
        let cache = cbm_resolve_cache_dir();
        if !cache.is_null() && !cbm_runtime_settings_init(cache) {
            return false;
        }
        #[cfg(unix)]
        cbm_hook_augment_arm_deadline();
    }
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_run_hook_frontend(
    client: *mut c_void,
    event: *const c_char,
    dialect: *const c_char,
    out: *mut libc::FILE,
) -> c_int {
    // SAFETY: the native reader returns malloc-owned NUL-terminated input or NULL.
    let input = unsafe { cbm_hook_augment_read_stdin() };
    if input.is_null() {
        return 0;
    }
    // SAFETY: input remains live until all native requests finish.
    let text = unsafe { CStr::from_ptr(input) }.to_bytes();
    let cwd = hook_cwd(text);
    let preferred = cwd.as_deref().map_or(ptr::null(), crate::ffi_output::c_str);
    // SAFETY: client and optional path/event/dialect remain live through context setup.
    if !unsafe {
        cbm_rust_set_client_context(client, preferred, 0, event, dialect, 250)
    } {
        // SAFETY: native reader transferred ownership of input.
        unsafe { cbm_entry_free(input.cast()) };
        return 0;
    }
    let mut response = ptr::null_mut();
    let mut length = 0;
    // SAFETY: the native request borrows input and writes the response and length.
    let status = unsafe {
        cbm_daemon_application_client_hook_augment(
            client,
            input,
            &mut response,
            &mut length,
            1500,
        )
    };
    // SAFETY: native reader transferred ownership of input.
    unsafe { cbm_entry_free(input.cast()) };
    if status == 1 && !response.is_null() && length > 0 && !out.is_null() {
        // SAFETY: native response owns exactly length initialized bytes.
        let bytes =
            unsafe { std::slice::from_raw_parts(response, length as usize) };
        let mut out = Stream(out);
        let _ = out.write_all(bytes);
        let _ = out.flush();
    }
    // SAFETY: the response contract transfers malloc ownership to the caller.
    unsafe { cbm_entry_free(response.cast()) };
    0
}

fn notice_due() -> bool {
    // SAFETY: native cache resolver returns a stable C string or NULL.
    let cache = unsafe { cbm_resolve_cache_dir() };
    if cache.is_null() {
        return false;
    }
    let mut marker = [0u8; 4096];
    // SAFETY: use the native formatter and filesystem APIs to preserve path and file semantics.
    unsafe {
        let written = libc::snprintf(
            marker.as_mut_ptr().cast(),
            marker.len(),
            c"%s/.hook-daemon-absent-notice".as_ptr(),
            cache,
        );
        if written <= 0 || written as usize >= marker.len() {
            return false;
        }
        let now = cbm_now_ms() / 1000;
        let mut seconds = 0;
        let stamp = cbm_fopen(marker.as_ptr().cast(), c"r".as_ptr());
        if !stamp.is_null() {
            let mut text = [0u8; 32];
            if !libc::fgets(text.as_mut_ptr().cast(), text.len() as c_int, stamp)
                .is_null()
            {
                seconds =
                    libc::strtoull(text.as_ptr().cast(), ptr::null_mut(), 10);
            }
            libc::fclose(stamp);
        }
        if seconds != 0 && now >= seconds && now - seconds < 900 {
            return false;
        }
        let update = cbm_fopen(marker.as_ptr().cast(), c"w".as_ptr());
        if !update.is_null() {
            let _ = writeln!(Stream(update), "{now}");
            libc::fclose(update);
        }
    }
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_hook_report_daemon(
    reason: c_int,
    dialect: *const c_char,
    out: *mut libc::FILE,
    err: *mut libc::FILE,
) {
    if out.is_null()
        || err.is_null()
        || (reason == 1 && !dialect.is_null())
        || !notice_due()
    {
        return;
    }
    if reason == 0 {
        let _ = Stream(err).write_all(b"mori: no CBM daemon is running, so graph augmentation is skipped. Start an MCP session or run `mori daemon start` to enable it.\n");
    }
    // SAFETY: the native notice function borrows the dialect and returns a static message or NULL.
    let notice = unsafe { cbm_hook_admission_notice(reason, dialect) };
    if !notice.is_null() {
        // SAFETY: native notice is NUL-terminated and lives through the write.
        let bytes = unsafe { CStr::from_ptr(notice) }.to_bytes();
        let mut out = Stream(out);
        let _ = out.write_all(bytes);
        let _ = out.flush();
    }
}
