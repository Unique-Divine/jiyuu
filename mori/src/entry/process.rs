//! Process-wide setup before entering a native role.

use std::ffi::{CStr, c_char, c_int};
use std::sync::OnceLock;

use crate::args::{self, Invocation, Parsed};
use crate::startup::{
    ProcessRole, argv_bytes, command_role, os_args, reserved_role,
};

unsafe extern "C" {
    fn cbm_alloc_init();
    fn cbm_log_set_crash_durable(enabled: bool);
    pub(super) fn cbm_resolve_cache_dir() -> *const c_char;
    fn cbm_runtime_settings_init(cache: *const c_char) -> bool;
    fn cbm_entry_version() -> *const c_char;
    fn cbm_mcp_tools_help_list() -> *mut c_char;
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

static INVOCATION: OnceLock<Option<Invocation>> = OnceLock::new();

/// The parsed command line of this process, once [`invocation`] has run.
/// The daemon, the index worker and hooks have none.
pub(crate) fn current() -> Option<&'static Invocation> {
    INVOCATION.get()?.as_ref()
}

/// Parse the command line once for the process. Help, `--version` and usage
/// errors print and exit here: nothing has started yet.
///
/// # Safety
/// `argv` holds `argc` NUL-terminated strings that outlive the process.
pub unsafe fn invocation(
    argc: c_int,
    argv: *const *mut c_char,
) -> Option<&'static Invocation> {
    INVOCATION
        .get_or_init(|| {
            // SAFETY: guaranteed by the caller.
            let args = unsafe { argv_bytes(argc, argv) };
            if reserved_role(args.clone()).is_some() {
                return None;
            }
            // SAFETY: the native version is a static NUL-terminated string.
            let version = unsafe { CStr::from_ptr(cbm_entry_version()) }
                .to_str()
                .unwrap_or_default();
            let parse = |tools, keys| {
                args::parse(
                    args::command(version, tools, keys),
                    os_args(args.clone()),
                )
            };
            let error = match parse(None, None) {
                Ok(invocation) => {
                    if !invocation.ignored.is_empty() {
                        // One line on stderr: stdout is the MCP channel.
                        eprintln!(
                            "mori: ignoring unknown options {:?}",
                            invocation.ignored
                        );
                    }
                    return Some(invocation);
                }
                Err(error) => error,
            };
            if error.kind() != clap::error::ErrorKind::DisplayHelp {
                error.exit();
            }
            // Only help pays for the tool list and the config key table.
            // SAFETY: the allocators are bound before the native listing,
            // which returns NULL or a NUL-terminated string.
            let tools = unsafe {
                cbm_alloc_init();
                cbm_rust_init_diagnostics(cbm_entry_version(), true, false);
                let tools = cbm_mcp_tools_help_list();
                (!tools.is_null())
                    .then(|| CStr::from_ptr(tools).to_string_lossy().into())
            };
            let keys = crate::config_cli::key_help();
            parse(tools, Some(keys)).err().unwrap_or(error).exit()
        })
        .as_ref()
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
    // SAFETY: argc and argv come from the native process entry or Windows
    // conversion and stay live for the process.
    let (args, invocation) =
        unsafe { (argv_bytes(argc, argv), invocation(argc, argv)) };
    let role = match invocation {
        Some(invocation) => command_role(&invocation.command),
        None => reserved_role(args.clone()).unwrap_or(ProcessRole::Invalid),
    };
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
    let command = invocation.map(|invocation| &invocation.command);
    if let Some(Parsed::Dev(_) | Parsed::Ui(_)) = command {
        error(b"mori: this build does not include that command\n");
        return 2;
    }
    #[cfg(unix)]
    if !matches!(role, ProcessRole::Worker | ProcessRole::Daemon)
        && let Err(err) = super::home::prepare(invocation, args)
    {
        if matches!(role, ProcessRole::HookClient) {
            return 0;
        }
        eprintln!("mori: {err}");
        return 2;
    }
    if !matches!(role, ProcessRole::Stateless | ProcessRole::HookClient) {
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
    if matches!(command, Some(Parsed::Cli(args)) if args.iter().any(|arg| arg == "--quiet"))
    {
        // SAFETY: apply quiet before local coordination writes diagnostics.
        unsafe { cbm_cli_diagnostics_configure(true, false) };
    }
    // SAFETY: the native continuation receives the live argv and the captured parent.
    unsafe { cbm_entry_run_role(argc, argv, role, parent) }
}
