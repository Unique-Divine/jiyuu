//! Entry points declared by cli/cli.h (the config store) and
//! cli/runtime_settings.h, and the C helpers the settings read.

use std::cell::UnsafeCell;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, RwLock};

use super::runtime::{self, Host, Process, Runtime, UiConfig};
use super::store::{self, ConfigStore};

const CLI_ERR: c_int = -1;
/// `DIR_PERMS` in cli.c.
const DIR_PERMS: c_int = 0o750;
const MKDIR_FOLLOW_OWNED: c_uint = 1;
const MEM_CLASS_OTHER: c_int = 0;
const VALUE_CAP: usize = 256;
const PATH_CAP: usize = 4096;
/// The size of `cbm_config_get`'s per-thread result buffer.
const RESULT_CAP: usize = 4096;
const POLICY_ERROR_CAP: usize = 256;

type EnvironmentResolver =
    unsafe extern "C" fn(name: *const c_char, value: *mut *const c_char) -> bool;

unsafe extern "C" {
    fn cbm_alloc(class: c_int, bytes: usize) -> *mut c_void;
    fn cbm_mkdir_p(path: *const c_char, mode: c_int) -> bool;
    fn cbm_mkdir_p_ex(path: *const c_char, mode: c_int, policy: c_uint) -> bool;
    fn cbm_canonical_path(
        path: *const c_char,
        out: *mut c_char,
        out_size: usize,
    ) -> c_int;
    fn cbm_is_dir(path: *const c_char) -> bool;
    fn cbm_normalize_path_sep(path: *mut c_char) -> *mut c_char;
    fn cbm_daemon_ipc_private_directory_secure(path: *const c_char) -> bool;
    fn cbm_native_getenv(
        name: *const c_char,
        buffer: *mut c_char,
        size: usize,
        fallback: *const c_char,
    ) -> *const c_char;
    fn cbm_set_environment_resolver(resolver: Option<EnvironmentResolver>);
    fn cbm_resolve_cache_dir() -> *const c_char;
    fn cbm_log_get_level() -> c_int;
    fn cbm_log_get_format() -> c_int;
    fn cbm_ui_config_load(config: *mut UiConfig);
    fn cbm_ui_config_load_legacy(config: *mut UiConfig);
    fn cbm_ui_config_save(config: *const UiConfig) -> bool;
    fn cbm_index_policy_init(policy: *mut c_void);
    fn cbm_index_policy_key_count() -> usize;
    fn cbm_index_policy_key_at(index: usize) -> *const c_char;
    fn cbm_index_policy_default_value(key: *const c_char) -> *const c_char;
    fn cbm_index_policy_set(
        policy: *mut c_void,
        key: *const c_char,
        value: *const c_char,
        error: *mut c_char,
        error_size: usize,
    ) -> bool;
}

/// Borrows a C string argument. NULL is `None`.
///
/// # Safety
/// A non-null `text` is NUL-terminated and outlives `'a`.
unsafe fn arg<'a>(text: *const c_char) -> Option<&'a CStr> {
    // SAFETY: the caller guarantees a live C string.
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) })
}

#[cfg(unix)]
fn path(text: &CStr) -> Option<&Path> {
    use std::os::unix::ffi::OsStrExt;
    Some(Path::new(std::ffi::OsStr::from_bytes(text.to_bytes())))
}

// The C program passes UTF-8 paths on Windows.
#[cfg(not(unix))]
fn path(text: &CStr) -> Option<&Path> {
    text.to_str().ok().map(Path::new)
}

fn c_path(path: &Path) -> Option<CString> {
    CString::new(path.as_os_str().as_encoded_bytes()).ok()
}

/// The C program's side of the settings.
struct Native;

/// `cbm_canonical_path` with separators normalized.
fn canonical(path: &CStr) -> Option<PathBuf> {
    let mut out = [0 as c_char; PATH_CAP];
    // SAFETY: `path` is a C string and `out` has the 4096 bytes that
    // cbm_canonical_path requires. On success it holds a C string, which
    // cbm_normalize_path_sep edits in place.
    let text = unsafe {
        if cbm_canonical_path(path.as_ptr(), out.as_mut_ptr(), out.len()) == 0 {
            return None;
        }
        CStr::from_ptr(cbm_normalize_path_sep(out.as_mut_ptr()))
    };
    self::path(text).map(Path::to_owned)
}

impl Host for Native {
    fn canonical_cache(&self, cache: &Path, create: bool) -> Option<PathBuf> {
        let cache = c_path(cache).filter(|cache| !cache.is_empty())?;
        let mut ready = canonical(&cache);
        // SAFETY: `cache` is a C string.
        if ready.is_none()
            && create
            && unsafe { cbm_mkdir_p(cache.as_ptr(), 0o700) }
        {
            ready = canonical(&cache);
        }
        let ready = ready?;
        let text = c_path(&ready)?;
        // SAFETY: `text` is a C string.
        unsafe {
            (cbm_is_dir(text.as_ptr())
                && cbm_daemon_ipc_private_directory_secure(text.as_ptr()))
            .then_some(ready)
        }
    }

    fn canonical_path(&self, path: &Path) -> Option<PathBuf> {
        canonical(&c_path(path)?)
    }

    fn inherited_env(&self, key: &str) -> Option<String> {
        let key = CString::new(key).ok()?;
        let mut out = [0 as c_char; VALUE_CAP];
        // SAFETY: `key` is a C string and `out` has `VALUE_CAP` bytes. A
        // non-null result is `out` holding a C string.
        let value = unsafe {
            arg(cbm_native_getenv(
                key.as_ptr(),
                out.as_mut_ptr(),
                out.len(),
                ptr::null(),
            ))
        }?;
        Some(value.to_string_lossy().into_owned())
    }

    fn legacy_ui(&self) -> UiConfig {
        let mut config = UiConfig {
            enabled: false,
            port: 0,
        };
        // SAFETY: UiConfig mirrors cbm_ui_config_t, which C fills.
        unsafe { cbm_ui_config_load_legacy(&mut config) };
        config
    }

    fn log_level(&self) -> u32 {
        // SAFETY: reads the process log level.
        unsafe { cbm_log_get_level() as u32 }
    }

    fn log_format_json(&self) -> bool {
        // SAFETY: reads the process log format. 1 is CBM_LOG_FORMAT_JSON.
        unsafe { cbm_log_get_format() == 1 }
    }
}

/// The UI settings as `mori config` shows them: the legacy file, then saved
/// overrides.
pub(crate) fn ui_config() -> UiConfig {
    let mut config = UiConfig {
        enabled: false,
        port: 0,
    };
    // SAFETY: UiConfig mirrors cbm_ui_config_t, which C fills.
    unsafe { cbm_ui_config_load(&mut config) };
    config
}

pub(crate) fn save_ui_config(config: UiConfig) -> bool {
    // SAFETY: UiConfig mirrors cbm_ui_config_t, which C only reads.
    unsafe { cbm_ui_config_save(&config) }
}

/// ABI mirror of `cbm_index_resource_policy_t` (four limits).
#[repr(C)]
#[derive(Default)]
struct IndexPolicy([IndexLimit; 4]);

#[repr(C)]
#[derive(Default)]
struct IndexLimit {
    enabled: bool,
    value: u64,
}

/// Validates `value` for an index-policy key. `None` when `key` is not one;
/// the error is the message C wrote.
pub(crate) fn check_index_policy(
    key: &CStr,
    value: &CStr,
) -> Option<Result<(), Vec<u8>>> {
    // SAFETY: the key table holds static C strings for every index below
    // the count.
    let known = unsafe {
        (0..cbm_index_policy_key_count())
            .any(|index| arg(cbm_index_policy_key_at(index)) == Some(key))
    };
    if !known {
        return None;
    }
    let mut candidate = IndexPolicy::default();
    let mut error = [0 as c_char; POLICY_ERROR_CAP];
    // SAFETY: `candidate` has the layout of the C policy, the strings are
    // live, and C writes at most `error.len()` bytes ending in NUL.
    let message = unsafe {
        let policy = (&raw mut candidate).cast();
        cbm_index_policy_init(policy);
        if cbm_index_policy_set(
            policy,
            key.as_ptr(),
            value.as_ptr(),
            error.as_mut_ptr(),
            error.len(),
        ) {
            return Some(Ok(()));
        }
        // The last byte stays NUL whatever C wrote.
        error[POLICY_ERROR_CAP - 1] = 0;
        CStr::from_ptr(error.as_ptr()).to_bytes().to_vec()
    };
    Some(Err(message))
}

/// Opens the config store in `cache_dir`, creating the directory as
/// `cbm_config_open` does.
pub(crate) fn open_store(cache_dir: &CStr) -> Option<ConfigStore> {
    // SAFETY: `cache_dir` is a C string. Open reports a missing directory.
    unsafe {
        cbm_mkdir_p_ex(cache_dir.as_ptr(), DIR_PERMS, MKDIR_FOLLOW_OWNED);
    }
    ConfigStore::open(path(cache_dir)?)
}

/// Opens the config store in the resolved cache directory.
pub(crate) fn open_default_store() -> Option<ConfigStore> {
    // SAFETY: the result is NULL or a static C string.
    open_store(unsafe { arg(cbm_resolve_cache_dir()) }?)
}

/// `cbm_config_t`. One daemon-owned store serves concurrent session threads.
pub struct Config(Mutex<ConfigStore>);

impl Config {
    fn store(&self) -> MutexGuard<'_, ConfigStore> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// # Safety
/// `cache_dir` is NULL or a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_config_open(
    cache_dir: *const c_char,
) -> *mut Config {
    // SAFETY: the caller supplies a C string or NULL.
    match unsafe { arg(cache_dir) }.and_then(open_store) {
        Some(store) => Box::into_raw(Box::new(Config(Mutex::new(store)))),
        None => ptr::null_mut(),
    }
}

/// # Safety
/// `config` is NULL or an open store that no other call is using.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_config_close(config: *mut Config) {
    if !config.is_null() {
        // SAFETY: cbm_config_open made this box and C closes it once.
        drop(unsafe { Box::from_raw(config) });
    }
}

/// Runs `read` on an open store and a key. `None` when either is NULL.
///
/// # Safety
/// `config` is NULL or an open store; `key` is NULL or a C string.
unsafe fn read<T>(
    config: *const Config,
    key: *const c_char,
    read: impl FnOnce(&ConfigStore, &[u8]) -> T,
) -> Option<T> {
    // SAFETY: the caller supplies an open store and a C string, or NULL.
    let (config, key) = unsafe { (config.as_ref()?, arg(key)?) };
    Some(read(&config.store(), key.to_bytes()))
}

thread_local! {
    // A later read in one thread must not overwrite a borrowed result that
    // another live thread is still consuming.
    static RESULT: UnsafeCell<[c_char; RESULT_CAP]> =
        const { UnsafeCell::new([0; RESULT_CAP]) };
}

/// Returns `default_value` when the key is not set. A stored value stays
/// valid until the next call on the same thread.
///
/// # Safety
/// `config` is NULL or an open store; `key` and `default_value` are NULL or
/// C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_config_get(
    config: *mut Config,
    key: *const c_char,
    default_value: *const c_char,
) -> *const c_char {
    // SAFETY: the caller upholds read's contract.
    let Some(value) = unsafe { read(config, key, ConfigStore::get) }.flatten()
    else {
        return default_value;
    };
    RESULT.with(|result| {
        let result = result.get().cast::<c_char>();
        // SAFETY: the buffer belongs to this thread and nothing else
        // borrows it here. The store cut the value below RESULT_CAP bytes,
        // so the value and its NUL fit.
        unsafe {
            ptr::copy_nonoverlapping(value.as_ptr().cast(), result, value.len());
            result.add(value.len()).write(0);
        }
        result.cast_const()
    })
}

/// # Safety
/// `config` is NULL or an open store; `key` is NULL or a C string; `value`
/// is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_config_get_bool_set(
    config: *mut Config,
    key: *const c_char,
    value: *mut bool,
) -> bool {
    // SAFETY: the caller upholds read's contract.
    let Some(parsed) =
        unsafe { read(config, key, ConfigStore::get_bool_set) }.flatten()
    else {
        return false;
    };
    if !value.is_null() {
        // SAFETY: the caller supplies a writable bool.
        unsafe { value.write(parsed) };
    }
    true
}

/// # Safety
/// `config` is NULL or an open store; `key` is NULL or a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_config_get_bool(
    config: *mut Config,
    key: *const c_char,
    default_value: bool,
) -> bool {
    // SAFETY: the caller upholds read's contract.
    unsafe { read(config, key, |store, key| store.get_bool(key, default_value)) }
        .unwrap_or(default_value)
}

/// # Safety
/// `config` is NULL or an open store; `key` is NULL or a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_config_get_int(
    config: *mut Config,
    key: *const c_char,
    default_value: c_int,
) -> c_int {
    // SAFETY: the caller upholds read's contract.
    unsafe { read(config, key, |store, key| store.get_int(key, default_value)) }
        .unwrap_or(default_value)
}

/// # Safety
/// `config` is NULL or an open store; `key` and `value` are NULL or C
/// strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_config_set(
    config: *mut Config,
    key: *const c_char,
    value: *const c_char,
) -> c_int {
    // SAFETY: the caller supplies an open store and C strings, or NULL.
    let stored = unsafe {
        match (config.as_ref(), arg(key), arg(value)) {
            (Some(config), Some(key), Some(value)) => {
                config.store().set(key.to_bytes(), value.to_bytes()).is_ok()
            }
            _ => false,
        }
    };
    if stored { 0 } else { CLI_ERR }
}

/// # Safety
/// `config` is NULL or an open store; `key` is NULL or a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_config_delete(
    config: *mut Config,
    key: *const c_char,
) -> c_int {
    // SAFETY: the caller supplies an open store and a C string, or NULL.
    let deleted = unsafe {
        match (config.as_ref(), arg(key)) {
            (Some(config), Some(key)) => {
                config.store().delete(key.to_bytes()).is_ok()
            }
            _ => false,
        }
    };
    if deleted { 0 } else { CLI_ERR }
}

/// Whether the background watcher runs (default true, also for NULL).
///
/// # Safety
/// `config` is NULL or an open store.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_config_watcher_enabled(
    config: *mut Config,
) -> bool {
    // SAFETY: the caller supplies an open store or NULL.
    let config = unsafe { config.as_ref() };
    store::watcher_enabled(config.map(Config::store).as_deref())
}

/// Whether non-git roots are polled (default false, also for NULL).
///
/// # Safety
/// `config` is NULL or an open store.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_config_watch_non_git(config: *mut Config) -> bool {
    // SAFETY: the caller supplies an open store or NULL.
    let config = unsafe { config.as_ref() };
    store::watch_non_git(config.map(Config::store).as_deref())
}

/// Loads and validates the operator's index limits. An invalid stored value
/// fails instead of silently disabling a guard.
///
/// # Safety
/// `config` is NULL or an open store; `policy` is NULL or a writable
/// `cbm_index_resource_policy_t`; `error` is NULL or has `error_size`
/// writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_config_load_index_policy(
    config: *mut Config,
    policy: *mut c_void,
    error: *mut c_char,
    error_size: usize,
) -> bool {
    // SAFETY: the caller supplies an open store or NULL.
    let Some(config) =
        (unsafe { config.as_ref() }).filter(|_| !policy.is_null())
    else {
        const MESSAGE: &[u8] = b"index resource configuration is unavailable\0";
        if !error.is_null() && error_size > 0 {
            let length = MESSAGE.len().min(error_size);
            // SAFETY: the caller's buffer has `error_size` bytes; the copy
            // stays inside it and ends in NUL, as snprintf does.
            unsafe {
                ptr::copy_nonoverlapping(MESSAGE.as_ptr().cast(), error, length);
                error.add(length - 1).write(0);
            }
        }
        return false;
    };
    // SAFETY: `policy` is the caller's policy. Keys and defaults are static
    // C strings for every index below the count, and `stored` outlives the
    // call that reads it.
    unsafe {
        cbm_index_policy_init(policy);
        for index in 0..cbm_index_policy_key_count() {
            let key = cbm_index_policy_key_at(index);
            let Some(name) = arg(key) else {
                return false;
            };
            let stored = config
                .store()
                .get(name.to_bytes())
                .and_then(|value| CString::new(value).ok());
            let value = stored.as_deref().map_or_else(
                || cbm_index_policy_default_value(key),
                CStr::as_ptr,
            );
            if !cbm_index_policy_set(policy, key, value, error, error_size) {
                return false;
            }
        }
    }
    true
}

/// The config-key table, so a C test can prove a key is discoverable.
#[cfg(feature = "native-engine-test-seams")]
#[unsafe(no_mangle)]
pub extern "C" fn cbm_cli_config_key_count_for_testing() -> usize {
    store::KEYS.len()
}

#[cfg(feature = "native-engine-test-seams")]
#[unsafe(no_mangle)]
pub extern "C" fn cbm_cli_config_key_at_for_testing(
    index: usize,
) -> *const c_char {
    store::KEYS
        .get(index)
        .map_or(ptr::null(), |key| key.name.as_ptr())
}

/// The settings this process read at startup. Leaked on purpose: the
/// environment resolver hands C pointers into it for the life of the process.
static PROCESS: RwLock<Option<&'static Process>> = RwLock::new(None);
static HTTP_PORT: AtomicI32 = AtomicI32::new(0);

fn process() -> Option<&'static Process> {
    *PROCESS.read().unwrap_or_else(PoisonError::into_inner)
}

fn runtime() -> Runtime<'static> {
    Runtime {
        host: &Native,
        process: process(),
        http_port: HTTP_PORT.load(Ordering::Relaxed),
    }
}

unsafe extern "C" fn resolve_environment(
    name: *const c_char,
    value: *mut *const c_char,
) -> bool {
    // SAFETY: C passes a C string or NULL.
    let Some(name) = (unsafe { arg(name) }) else {
        return false;
    };
    let Some(resolved) =
        process().and_then(|process| process.resolve(name.to_bytes()))
    else {
        return false;
    };
    // SAFETY: C passes a writable slot. The string is static or lives in the
    // leaked process settings.
    unsafe { value.write(resolved.map_or(ptr::null(), CStr::as_ptr)) };
    true
}

/// Call once before starting threads or initializing subsystems that read
/// the environment.
///
/// # Safety
/// `cache_dir` is NULL or a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_runtime_settings_init(
    cache_dir: *const c_char,
) -> bool {
    // SAFETY: the caller supplies a C string or NULL.
    let Some(canonical) = unsafe { arg(cache_dir) }
        .and_then(path)
        .and_then(|cache| Native.canonical_cache(cache, true))
    else {
        return false;
    };
    if let Some(process) = process() {
        return process.cache() == canonical;
    }
    let Some(loaded) = Process::load(&Native, canonical) else {
        return false;
    };
    *PROCESS.write().unwrap_or_else(PoisonError::into_inner) =
        Some(Box::leak(Box::new(loaded)));
    // SAFETY: the resolver is a static function.
    unsafe { cbm_set_environment_resolver(Some(resolve_environment)) };
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn cbm_runtime_settings_initialized() -> bool {
    process().is_some()
}

/// The HTTP handler supplies its bound port for truthful listener state.
#[unsafe(no_mangle)]
pub extern "C" fn cbm_runtime_settings_note_http_port(port: c_int) {
    HTTP_PORT.store(port, Ordering::Relaxed);
}

/// Copies JSON into memory the caller releases with
/// `cbm_free(CBM_MEM_CLASS_OTHER, json)`.
fn json_result(json: Option<String>) -> *mut c_char {
    let Some(json) = json else {
        return ptr::null_mut();
    };
    // SAFETY: cbm_alloc returns NULL or `json.len() + 1` writable bytes.
    unsafe {
        let out = cbm_alloc(MEM_CLASS_OTHER, json.len() + 1).cast::<c_char>();
        if !out.is_null() {
            ptr::copy_nonoverlapping(json.as_ptr().cast(), out, json.len());
            out.add(json.len()).write(0);
        }
        out
    }
}

/// # Safety
/// `cache_dir` is NULL or a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_runtime_settings_get_json(
    cache_dir: *const c_char,
) -> *mut c_char {
    // SAFETY: the caller supplies a C string or NULL.
    let cache = unsafe { arg(cache_dir) }.and_then(path);
    json_result(cache.and_then(|cache| runtime::get_json(&runtime(), cache)))
}

/// # Safety
/// `cache_dir` is NULL or a C string; `body` is NULL or has `length`
/// readable bytes; `status` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_runtime_settings_apply_json(
    cache_dir: *const c_char,
    body: *const c_char,
    length: usize,
    status: *mut c_int,
) -> *mut c_char {
    // SAFETY: the caller supplies `length` readable bytes or NULL, and a C
    // string or NULL.
    let (body, cache) = unsafe {
        (
            (!body.is_null())
                .then(|| std::slice::from_raw_parts(body.cast::<u8>(), length)),
            arg(cache_dir).and_then(path),
        )
    };
    // The request checks run before storage opens, as in C.
    let (code, json) =
        runtime::apply_json(&runtime(), cache.unwrap_or(Path::new("")), body);
    if !status.is_null() {
        // SAFETY: the caller supplies a writable int.
        unsafe { status.write(c_int::from(code)) };
    }
    json_result(json)
}

/// Replaces `*enabled` and `*port` with their saved overrides, if any.
///
/// # Safety
/// `enabled` and `port` are valid for reads and writes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_runtime_settings_load_ui(
    enabled: *mut bool,
    port: *mut c_int,
) {
    // SAFETY: the cache directory is NULL or a static C string, and the
    // caller's pointers are valid.
    unsafe {
        let Some(cache) = arg(cbm_resolve_cache_dir()).and_then(path) else {
            return;
        };
        let mut config = UiConfig {
            enabled: enabled.read(),
            port: port.read(),
        };
        runtime::load_ui(&Native, cache, &mut config);
        enabled.write(config.enabled);
        port.write(config.port);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cbm_runtime_settings_save_ui(
    enabled: bool,
    port: c_int,
) -> bool {
    // SAFETY: the cache directory is NULL or a static C string.
    let cache = unsafe { arg(cbm_resolve_cache_dir()) }.and_then(path);
    cache.is_some_and(|cache| {
        runtime::save_ui(&Native, cache, UiConfig { enabled, port })
    })
}

/// Single-threaded test teardown.
#[cfg(test)]
fn reset_for_tests() {
    // SAFETY: clearing the resolver takes no pointers.
    unsafe { cbm_set_environment_resolver(None) };
    *PROCESS.write().unwrap_or_else(PoisonError::into_inner) = None;
    HTTP_PORT.store(0, Ordering::Relaxed);
}

#[cfg(test)]
#[path = "ffi_test.rs"]
mod tests;
