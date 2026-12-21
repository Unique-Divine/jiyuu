//! Process-wide setup before entering a native role.

use std::ffi::{c_char, c_int};

use crate::startup::{ProcessRole, argv_bytes, unknown_command};

unsafe extern "C" {
    fn cbm_alloc_init();
    fn cbm_daemon_process_role(
        argc: c_int,
        argv: *const *mut c_char,
    ) -> ProcessRole;
    fn cbm_log_set_crash_durable(enabled: bool);
    fn cbm_resolve_cache_dir() -> *const c_char;
    fn cbm_runtime_settings_init(cache: *const c_char) -> bool;
    fn cbm_entry_version() -> *const c_char;
    fn cbm_rust_enable_requested_profile(argc: c_int, argv: *const *mut c_char);
    fn cbm_rust_init_diagnostics(
        version: *const c_char,
        quiet: bool,
        worker: bool,
    );
    fn cbm_cli_diagnostics_configure(quiet: bool, verbose: bool);
    fn cbm_entry_run_role(
        argc: c_int,
        argv: *mut *mut c_char,
        role: ProcessRole,
        parent: u32,
    ) -> c_int;
}

#[cfg(windows)]
unsafe extern "C" {
    fn cbm_rust_win_parent_pid_from_snapshot() -> u32;
    fn cbm_rust_win_utf8_argv(out_argc: *mut c_int) -> *mut *mut c_char;
}

fn error(message: &[u8]) {
    crate::ffi_output::bytes(message);
    crate::config_cli::c_stdio_write(true, message);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_entry_main(
    argc: c_int,
    argv: *mut *mut c_char,
) -> c_int {
    // SAFETY: allocator binding must be the first operation of process entry.
    unsafe { cbm_alloc_init() };
    // Capture the parent before argv conversion, logging, or settings loading.
    #[cfg(unix)]
    // SAFETY: getppid reads the current process parent.
    let parent = unsafe { libc::getppid() } as u32;
    #[cfg(windows)]
    // SAFETY: the native Windows snapshot returns this process's parent PID.
    let parent = unsafe { cbm_rust_win_parent_pid_from_snapshot() };

    #[cfg(windows)]
    let (argc, argv) = {
        let mut wide_argc = 0;
        // SAFETY: wide arguments are retained for the lifetime of the process.
        let wide = unsafe { cbm_rust_win_utf8_argv(&mut wide_argc) };
        if wide.is_null() {
            (argc, argv)
        } else {
            (wide_argc, wide)
        }
    };
    // SAFETY: argc and argv come from the native process entry or Windows conversion.
    let role = unsafe { cbm_daemon_process_role(argc, argv) };
    let worker = matches!(role, ProcessRole::Worker);
    if worker {
        // SAFETY: no worker output has been written, so native stderr can be made durable.
        unsafe { cbm_log_set_crash_durable(true) };
    }
    if matches!(role, ProcessRole::Invalid) {
        error(b"mori: invalid internal process arguments\n");
        return 1;
    }
    #[cfg(unix)]
    if matches!(role, ProcessRole::Daemon) {
        // SAFETY: the daemon must set its private file mask before any writes.
        unsafe { libc::umask(0o77) };
    }
    // SAFETY: the process argv remains live for the duration of entry.
    let args = unsafe { argv_bytes(argc, argv) };
    if let Some(word) = unknown_command(args.clone()) {
        error(
            &[
                b"mori: unknown command: ".as_slice(),
                word,
                b"\nRun `mori --help` for the commands.\n",
            ]
            .concat(),
        );
        return 2;
    }
    let configure_stateless = matches!(role, ProcessRole::Stateless)
        && args.clone().nth(1) == Some(b"config".as_slice());
    if !matches!(role, ProcessRole::Stateless | ProcessRole::HookClient)
        || configure_stateless
    {
        // SAFETY: the native resolver returns a static path or NULL and the
        // settings loader runs before role threads start.
        let loaded = unsafe {
            let cache = cbm_resolve_cache_dir();
            cache.is_null() || cbm_runtime_settings_init(cache)
        };
        if !loaded {
            error(b"mori: could not load saved runtime settings\n");
            return 1;
        }
    }
    let quiet = !matches!(role, ProcessRole::Daemon | ProcessRole::Worker);
    // SAFETY: diagnostics setup is still single threaded; the version is static.
    unsafe { cbm_rust_init_diagnostics(cbm_entry_version(), quiet, worker) };
    if matches!(role, ProcessRole::LocalCli)
        && args.skip(1).any(|arg| arg == b"--quiet")
    {
        // SAFETY: apply quiet before local coordination writes diagnostics.
        unsafe { cbm_cli_diagnostics_configure(true, false) };
    }
    // SAFETY: the native continuation receives the live argv and the captured parent.
    unsafe { cbm_entry_run_role(argc, argv, role, parent) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_prepare_info(
    argc: c_int,
    argv: *mut *mut c_char,
) -> *const c_char {
    // SAFETY: bind allocators first, then initialize diagnostics with the
    // native static build version and original argv.
    unsafe {
        cbm_alloc_init();
        let version = cbm_entry_version();
        cbm_rust_init_diagnostics(version, true, false);
        cbm_rust_enable_requested_profile(argc, argv);
        version
    }
}
