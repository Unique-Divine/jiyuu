//! The saved UI choice: `ui_enabled` and `ui_port`. The settings store holds
//! it; `<cache>/config.json` is the older form, read as a baseline and written
//! only by a process that never opened the store.

use std::ffi::{CStr, CString, c_char, c_int, c_uint};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::decorator_tags::json::{Value, parse};
use crate::settings::ffi as settings;
use crate::settings::runtime::UiConfig;
use crate::ui_handler::cache_path;

const DEFAULT: UiConfig = UiConfig {
    enabled: false,
    port: 9749,
};
const FILE_MAX: u64 = 4096;
const MKDIR_FOLLOW_OWNED: c_uint = 1;

const LOG_DEBUG: c_int = 0;
const LOG_WARN: c_int = 2;
const LOG_ERROR: c_int = 3;

unsafe extern "C" {
    static CBM_EMBEDDED_FILE_COUNT: c_int;
    fn cbm_resolve_cache_dir() -> *const c_char;
    fn cbm_is_dir(path: *const c_char) -> bool;
    fn cbm_mkdir_p_ex(path: *const c_char, mode: c_int, policy: c_uint) -> bool;
    fn cbm_log(level: c_int, message: *const c_char, ...);
}

/// The cache directory of this process, or `None` when it has no usable one.
pub(super) fn cache_dir() -> Option<CString> {
    // SAFETY: the result is NULL or a C string that lives until the next call
    // on this thread, and it is copied here.
    unsafe {
        let cache = cbm_resolve_cache_dir();
        (!cache.is_null()).then(|| CStr::from_ptr(cache).to_owned())
    }
}

/// The cache directory, or without one the directory `cbm_tmpdir` names.
pub(super) fn cache_or_temp_dir() -> CString {
    cache_dir().unwrap_or_else(|| {
        let temporary = if cfg!(windows) {
            ["TEMP", "TMP"]
                .into_iter()
                .find_map(|name| std::env::var(name).ok())
                .unwrap_or_else(|| ".".into())
        } else {
            "/tmp".into()
        };
        CString::new(temporary).unwrap_or_default()
    })
}

fn log(level: c_int, event: &CStr, path: &CStr, reason: Option<&CStr>) {
    // The fields end at the first NULL key.
    let (key, reason) = match reason {
        Some(reason) => (c"reason".as_ptr(), reason.as_ptr()),
        None => (ptr::null(), ptr::null()),
    };
    // SAFETY: every argument is a live C string, and a NULL key ends them.
    unsafe {
        cbm_log(
            level,
            event.as_ptr(),
            c"path".as_ptr(),
            path.as_ptr(),
            key,
            reason,
            ptr::null::<c_char>(),
        );
    }
}

fn config_path(dir: &CStr) -> CString {
    let path = [dir.to_bytes(), b"/config.json"].concat();
    CString::new(path).expect("C strings have no inner NUL")
}

/// The file's bytes. `Err` when it cannot be opened, and `None` when it is
/// empty, too long or unreadable.
fn read_file(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let mut file = File::open(path)?;
    let length = file.metadata().map_or(0, |metadata| metadata.len());
    let mut bytes = Vec::new();
    let usable =
        (1..=FILE_MAX).contains(&length) && file.read_to_end(&mut bytes).is_ok();
    Ok(usable.then_some(bytes))
}

/// `config.json` or the defaults, before saved settings apply.
pub(crate) fn load_legacy() -> UiConfig {
    let mut config = DEFAULT;
    let text = config_path(&cache_or_temp_dir());
    let bytes = match cache_path(&text).map(read_file) {
        Some(Ok(Some(bytes))) => bytes,
        Some(Ok(None)) => return config,
        _ => {
            // Without a file, a build that has the frontend turns it on.
            // SAFETY: the count is fixed at link time.
            config.enabled = unsafe { CBM_EMBEDDED_FILE_COUNT } > 0;
            return config;
        }
    };
    let Some(root) = parse(&bytes) else {
        log(LOG_WARN, c"ui.config.corrupt", &text, None);
        return config;
    };
    if let Some(&Value::Bool(enabled)) = root.get("ui_enabled") {
        config.enabled = enabled;
    }
    // C read the port into an int, dropping the high bits.
    if let Some(port) = root.get("ui_port").and_then(Value::integer)
        && (1..=65535).contains(&(port as c_int))
    {
        config.port = port as c_int;
    }
    config
}

/// `load_legacy` with the saved settings applied.
pub(crate) fn load() -> UiConfig {
    let mut config = load_legacy();
    settings::load_ui(&mut config);
    config
}

/// The UI port for a cold `daemon start`, or `None` for no UI. A bare start
/// honors the saved choice, even a disabled UI. An explicit port or `--open`
/// asks for the UI, and the caller saves that choice.
pub(crate) fn daemon_start_port(
    saved: &UiConfig,
    requested_port: c_int,
    open_browser: bool,
) -> Option<c_int> {
    if requested_port > 0 {
        Some(requested_port)
    } else {
        (saved.enabled || open_browser).then_some(saved.port)
    }
}

/// A new owner-only file beside `path`.
fn create_temporary(path: &Path) -> io::Result<(PathBuf, File)> {
    static SEQUENCE: AtomicU32 = AtomicU32::new(0);
    loop {
        let mut name = path.as_os_str().to_owned();
        name.push(format!(
            ".tmp.{}.{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.open(&name) {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            file => return Ok((name.into(), file?)),
        }
    }
}

/// Make the rename durable. Some filesystems cannot sync a directory; the
/// file itself is already synced there.
#[cfg(unix)]
fn sync_directory(directory: &Path) -> io::Result<()> {
    let unsupported = [libc::ENOTSUP, libc::EOPNOTSUPP, libc::EINVAL];
    match File::open(directory)?.sync_all() {
        Err(error)
            if !error
                .raw_os_error()
                .is_some_and(|code| unsupported.contains(&code)) =>
        {
            Err(error)
        }
        _ => Ok(()),
    }
}

#[cfg(not(unix))]
fn sync_directory(_: &Path) -> io::Result<()> {
    Ok(())
}

fn write_atomic(path: &Path, directory: &Path, json: &str) -> io::Result<()> {
    let (temporary, mut file) = create_temporary(path)?;
    let written = file
        .write_all(json.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    let published = written
        .and_then(|()| fs::rename(&temporary, path))
        .and_then(|()| sync_directory(directory));
    if published.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    published
}

/// Save both values as one generation.
pub(crate) fn save(config: UiConfig) -> bool {
    if settings::initialized() {
        return settings::save_ui(config);
    }
    if !(1..=65535).contains(&config.port) {
        log_refused();
        return false;
    }
    let directory = cache_or_temp_dir();
    let text = config_path(&directory);
    // SAFETY: the directory is a C string.
    let ready = unsafe {
        cbm_is_dir(directory.as_ptr())
            || cbm_mkdir_p_ex(directory.as_ptr(), 0o750, MKDIR_FOLLOW_OWNED)
            || cbm_is_dir(directory.as_ptr())
    };
    let (true, Some(path), Some(directory)) =
        (ready, cache_path(&text), cache_path(&directory))
    else {
        let reason = Some(c"create_directory");
        log(LOG_ERROR, c"ui.config.write_fail", &text, reason);
        return false;
    };
    let UiConfig { enabled, port } = config;
    let json = format!(
        "{{\n    \"ui_enabled\": {enabled},\n    \"ui_port\": {port}\n}}"
    );
    if write_atomic(path, directory, &json).is_err() {
        let reason = Some(c"atomic_publish");
        log(LOG_ERROR, c"ui.config.write_fail", &text, reason);
        return false;
    }
    log(LOG_DEBUG, c"ui.config.saved", &text, None);
    true
}

fn log_refused() {
    // SAFETY: every argument is a C string literal, and NULL ends them.
    unsafe {
        cbm_log(
            LOG_ERROR,
            c"ui.config.write_fail".as_ptr(),
            c"reason".as_ptr(),
            c"invalid_config".as_ptr(),
            ptr::null::<c_char>(),
        );
    }
}

/// # Safety
/// `config` is NULL or writable.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_ui_config_load(config: *mut UiConfig) {
    if !config.is_null() {
        // SAFETY: the caller supplies a writable config.
        unsafe { config.write(load()) };
    }
}

/// # Safety
/// `config` is NULL or readable.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_ui_config_save(config: *const UiConfig) -> bool {
    // SAFETY: the caller supplies a readable config or NULL.
    match unsafe { config.as_ref() } {
        Some(config) => save(*config),
        None => {
            log_refused();
            false
        }
    }
}

/// Copy the path of `config.json`, cut to fit `size` bytes with its NUL.
///
/// # Safety
/// `buffer` has `size` writable bytes, and `size` is positive.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_ui_config_path(buffer: *mut c_char, size: c_int) {
    let path = config_path(&cache_or_temp_dir());
    let length = path.count_bytes().min(size as usize - 1);
    // SAFETY: `length` and its NUL fit in the caller's buffer.
    unsafe {
        ptr::copy_nonoverlapping(path.as_ptr(), buffer, length);
        buffer.add(length).write(0);
    }
}

/// `daemon_start_port` for C. `port` receives 0 when no UI is requested.
///
/// # Safety
/// `saved` is NULL or readable, and `port` is NULL or writable.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_ui_config_daemon_start_ui(
    saved: *const UiConfig,
    requested_port: c_int,
    open_browser: bool,
    port: *mut c_int,
) -> bool {
    // SAFETY: the caller supplies a readable config or NULL.
    let start = unsafe { saved.as_ref() }.and_then(|saved| {
        daemon_start_port(saved, requested_port, open_browser)
    });
    if !port.is_null() {
        // SAFETY: the caller supplies a writable int.
        unsafe { port.write(start.unwrap_or(0)) };
    }
    start.is_some()
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "config_test.rs"]
mod ui;
