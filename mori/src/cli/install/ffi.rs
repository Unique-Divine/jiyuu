//! The C entry points of the install, uninstall and update commands, and
//! the installer functions the C tests still call.

use std::ffi::{CStr, c_char, c_int};
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::sync::Mutex;

use super::commands::{self, System};
use super::engine::{CLIENT_TOKENS, CLIENTS, Engine, cache_dir};
use super::prompt::Prompt;
use super::{indexes, mori_mcp, uninstall};
use crate::clients::{DetectedAgents, agent_client_by_stable_id};

/// `g_client_selection`, set by the C tests.
static SELECTION: Mutex<Option<String>> = Mutex::new(None);
/// `g_cli_self_path_override_for_test`.
pub(super) static SELF_PATH_OVERRIDE: Mutex<Option<String>> = Mutex::new(None);

fn lock<T>(slot: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

// SAFETY: `value` is NULL or a NUL-terminated string that outlives `'a`.
unsafe fn text<'a>(value: *const c_char) -> Option<&'a str> {
    if value.is_null() {
        return None;
    }
    // SAFETY: guaranteed by the caller.
    unsafe { CStr::from_ptr(value) }.to_str().ok()
}

// SAFETY: `value` is NULL or a NUL-terminated string.
unsafe fn config_path(value: *const c_char) -> Option<std::ffi::OsString> {
    if value.is_null() {
        return None;
    }
    // SAFETY: guaranteed by the caller.
    super::engine::os_string(unsafe { CStr::from_ptr(value) })
}

// SAFETY: `argv` holds `argc` pointers, each NULL or NUL-terminated.
unsafe fn arguments<'a>(argc: c_int, argv: *mut *mut c_char) -> Vec<&'a [u8]> {
    if argv.is_null() {
        return Vec::new();
    }
    (0..usize::try_from(argc).unwrap_or(0))
        .filter_map(|index| {
            // SAFETY: `index` is below `argc`.
            let argument = unsafe { *argv.add(index) };
            // SAFETY: a non-null argument is NUL-terminated.
            (!argument.is_null())
                .then(|| unsafe { CStr::from_ptr(argument) }.to_bytes())
        })
        .collect()
}

/// Run `command` on the process streams. C code before and after prints
/// through C stdio, so its buffer is flushed first to keep the order.
fn on_streams(
    command: impl FnOnce(&mut dyn Write, &mut dyn Write) -> i32,
) -> c_int {
    // SAFETY: fflush(NULL) flushes every open C output stream.
    unsafe { libc::fflush(std::ptr::null_mut()) };
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr().lock();
    let status = command(&mut out, &mut err);
    let _ = out.flush();
    status
}

fn duplicate(text: &str) -> *mut c_char {
    // SAFETY: malloc returns NULL or `len + 1` writable bytes, which the
    // copy and the terminator fill. The C caller releases it with free.
    unsafe {
        let copy = libc::malloc(text.len() + 1).cast::<u8>();
        if !copy.is_null() {
            std::ptr::copy_nonoverlapping(text.as_ptr(), copy, text.len());
            *copy.add(text.len()) = 0;
        }
        copy.cast()
    }
}

/// # Safety
/// `argv` holds `argc` NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_cmd_install(
    argc: c_int,
    argv: *mut *mut c_char,
) -> c_int {
    // SAFETY: guaranteed by the caller.
    let args = unsafe { arguments(argc, argv) };
    on_streams(|mut out, mut err| {
        commands::install(&args, &mut System, &mut out, &mut err).unwrap_or(1)
    })
}

/// # Safety
/// `argv` holds `argc` NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_cmd_uninstall(
    argc: c_int,
    argv: *mut *mut c_char,
) -> c_int {
    // SAFETY: guaranteed by the caller.
    let args = unsafe { arguments(argc, argv) };
    on_streams(|out, err| {
        uninstall::uninstall(&args, &mut std::io::stdin().lock(), out, err)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn cbm_cmd_update(
    _argc: c_int,
    _argv: *mut *mut c_char,
) -> c_int {
    on_streams(|_, mut err| commands::update(&mut err).unwrap_or(1))
}

/// # Safety
/// Both arguments are NULL or NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_install_agent_configs(
    home: *const c_char,
    binary_path: *const c_char,
    force: bool,
    dry_run: bool,
) -> c_int {
    // SAFETY: guaranteed by the caller.
    let (Some(home), Some(binary_path)) =
        (unsafe { text(home) }, unsafe { text(binary_path) })
    else {
        return -1;
    };
    on_streams(|out, err| {
        let mut engine = Engine::new(out, err);
        engine.selection = lock(&SELECTION).clone();
        if engine.install_agent_configs(home, binary_path, force, dry_run) {
            0
        } else {
            -1
        }
    })
}

/// # Safety
/// Both arguments are NULL or NUL-terminated strings. The result is NULL or
/// a string the caller frees.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_build_install_plan_json(
    home: *const c_char,
    binary_path: *const c_char,
) -> *mut c_char {
    // SAFETY: guaranteed by the caller.
    let (Some(home), Some(binary_path)) =
        (unsafe { text(home) }, unsafe { text(binary_path) })
    else {
        return std::ptr::null_mut();
    };
    let mut json = None;
    on_streams(|out, err| {
        let mut engine = Engine::new(out, err);
        engine.selection = lock(&SELECTION).clone();
        json = engine.install_plan_json(home, binary_path, false);
        0
    });
    json.map_or(std::ptr::null_mut(), |json| duplicate(&json))
}

/// # Safety
/// Both arguments are NULL or NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_install_mori_claude_mcp(
    binary_path: *const c_char,
    config_path: *const c_char,
) -> c_int {
    // SAFETY: guaranteed by the caller.
    match (unsafe { text(binary_path) }, unsafe {
        self::config_path(config_path)
    }) {
        (Some(binary), Some(config)) => {
            mori_mcp::install_claude(binary, config) as c_int
        }
        _ => -1,
    }
}

/// # Safety
/// Both arguments are NULL or NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_install_mori_codex_mcp(
    binary_path: *const c_char,
    config_path: *const c_char,
) -> c_int {
    // SAFETY: guaranteed by the caller.
    match (unsafe { text(binary_path) }, unsafe {
        self::config_path(config_path)
    }) {
        (Some(binary), Some(config)) => {
            mori_mcp::install_codex(binary, config) as c_int
        }
        _ => -1,
    }
}

/// Returns 0 when the user cancelled, 1 to go on. The home argument is
/// unused: the cache directory comes from the environment, as in C.
#[unsafe(no_mangle)]
pub extern "C" fn cbm_install_handle_existing_indexes(
    _home: *const c_char,
    reset: bool,
    dry_run: bool,
) -> c_int {
    on_streams(|mut out, err| {
        let cache = cache_dir();
        let cache = cache.as_deref().map(Path::new);
        let terminal = std::io::stdin().is_terminal();
        let mut asked_err = Vec::new();
        let (proceed, delete) = indexes::prepare_install(
            cache,
            reset,
            dry_run,
            &mut out,
            |question, mut out| {
                Prompt::default().ask(
                    question,
                    terminal,
                    &mut std::io::stdin().lock(),
                    &mut out,
                    &mut asked_err,
                )
            },
        );
        let _ = err.write_all(&asked_err);
        if proceed && delete {
            let removed = indexes::remove(cache);
            let _ = writeln!(out, "Removed {removed} index(es).\n");
        }
        i32::from(proceed)
    })
}

/// # Safety
/// `spec` is NULL or NUL-terminated and `detected` points to the C
/// `cbm_detected_agents_t`: 26 flags in the order of the client table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_cli_clients_apply_selection_for_testing(
    spec: *const c_char,
    detected: *mut [bool; 26],
) -> bool {
    // SAFETY: guaranteed by the caller.
    let (spec, Some(flags)) = (unsafe { text(spec) }.unwrap_or(""), unsafe {
        detected.as_mut()
    }) else {
        return false;
    };
    let mut agents = DetectedAgents::default();
    for ((_, field, _), flag) in CLIENTS.iter().zip(flags.iter()) {
        *field(&mut agents) = *flag;
    }
    let mut selected = false;
    on_streams(|out, err| {
        selected = Engine::new(out, err).apply_selection(spec, &mut agents);
        0
    });
    for ((_, field, _), flag) in CLIENTS.iter().zip(flags.iter_mut()) {
        *flag = *field(&mut agents);
    }
    selected
}

#[unsafe(no_mangle)]
pub extern "C" fn cbm_cli_clients_count_for_testing() -> usize {
    CLIENT_TOKENS.len()
}

#[unsafe(no_mangle)]
pub extern "C" fn cbm_cli_clients_token_for_testing(
    index: usize,
) -> *const c_char {
    CLIENT_TOKENS
        .get(index)
        .map_or(std::ptr::null(), |token| token.as_ptr())
}

/// # Safety
/// `spec` is NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_cli_set_client_selection_for_testing(
    spec: *const c_char,
) {
    // SAFETY: guaranteed by the caller.
    *lock(&SELECTION) = unsafe { text(spec) }.map(str::to_owned);
}

/// # Safety
/// `stable_id` is NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_cli_selects_registry_client_for_testing(
    stable_id: *const c_char,
) -> bool {
    // SAFETY: guaranteed by the caller.
    let Some(profile) =
        unsafe { text(stable_id) }.and_then(agent_client_by_stable_id)
    else {
        return false;
    };
    let (mut out, mut err) = (std::io::sink(), std::io::sink());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.selection = lock(&SELECTION).clone();
    engine.selects_registry_client(profile.id)
}

/// # Safety
/// `self_path` is NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_cli_set_self_path_override_for_test(
    self_path: *const c_char,
) {
    // SAFETY: guaranteed by the caller.
    *lock(&SELF_PATH_OVERRIDE) = unsafe { text(self_path) }.map(str::to_owned);
}
