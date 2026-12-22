//! Native process entry adapters.

use std::ffi::{CStr, CString, OsString, c_char};
use std::io::{self, Write};

pub(super) struct Stream(pub(super) *mut libc::FILE);

impl Write for Stream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        crate::ffi_output::bytes(bytes);
        // SAFETY: the native entry supplies an open output stream.
        let count = unsafe {
            libc::fwrite(bytes.as_ptr().cast(), 1, bytes.len(), self.0)
        };
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        // SAFETY: the native entry supplies an open output stream.
        if unsafe { libc::fflush(self.0) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

unsafe extern "C" {
    fn cbm_workspace_cache_dir() -> *const c_char;
    fn cbm_workspace_home_dir() -> *const c_char;
    fn cbm_workspace_grant_list(
        cache: *const c_char,
        out: *mut c_char,
        size: usize,
    ) -> bool;
    fn cbm_workspace_grant_add(
        cache: *const c_char,
        home: *const c_char,
        path: *const c_char,
        sensitive: bool,
        broad: bool,
        err: *mut c_char,
        size: usize,
    ) -> bool;
    fn cbm_workspace_manifest_approve(
        cache: *const c_char,
        home: *const c_char,
        path: *const c_char,
        err: *mut c_char,
        size: usize,
    ) -> bool;
    fn cbm_canonical_path(
        path: *const c_char,
        out: *mut c_char,
        size: usize,
    ) -> libc::c_int;
    fn cbm_is_dir(path: *const c_char) -> bool;
}

fn c_string(value: &OsString) -> Option<CString> {
    CString::new(value.as_encoded_bytes()).ok()
}

// Keep the native workspace policy in charge of enrollment and refusals.
fn allow_root(
    options: &crate::args::AllowRoot,
    out: *mut libc::FILE,
    err: *mut libc::FILE,
) -> libc::c_int {
    let (mut out, mut err) = (Stream(out), Stream(err));
    let path = options.path.as_ref().and_then(c_string);
    // SAFETY: the native resolver returns a stable C string or NULL.
    let cache = unsafe { cbm_workspace_cache_dir() };
    // SAFETY: a non-null cache pointer references a NUL-terminated string.
    if cache.is_null() || unsafe { *cache == 0 } {
        let _ = err.write_all(b"error: cache directory could not be resolved\n");
        return 1;
    }
    if options.list || path.is_none() {
        let mut listing = [0u8; 8192];
        // SAFETY: the output buffer is writable and the cache string is valid.
        if unsafe {
            cbm_workspace_grant_list(
                cache,
                listing.as_mut_ptr().cast(),
                listing.len(),
            )
        } {
            let _ = out.write_all(b"allowed roots:\n");
            let _ = out.write_all(c_bytes(&listing));
        } else {
            let _ = out.write_all("no allowed roots recorded — indexing is unconfined apart from the always-refused roots (see docs/CONFIGURATION.md)\n".as_bytes());
        }
        if !options.list {
            let _ = err.write_all(b"usage: mori allow-root [--approve-sensitive | --approve-broad] <path>\n       mori allow-root --approve-manifest <project>\n       mori allow-root --list\n");
            return 1;
        }
        return 0;
    }
    let Some(path) = path else { return 1 };
    let mut canonical = [0u8; 1024];
    // SAFETY: both the input path and writable output buffer meet the native contract.
    if unsafe {
        cbm_canonical_path(
            path.as_ptr(),
            canonical.as_mut_ptr().cast(),
            canonical.len(),
        )
    } == 0
    {
        path_message(&mut err, b"error: cannot resolve path: ", path.to_bytes());
        return 1;
    }
    let canonical_ptr = canonical.as_ptr().cast();
    // SAFETY: successful canonicalization wrote a NUL-terminated path.
    if !options.approve_manifest && !unsafe { cbm_is_dir(canonical_ptr) } {
        path_message(&mut err, b"error: not a directory: ", c_bytes(&canonical));
        return 1;
    }
    let mut reason = [0u8; 1024];
    // SAFETY: native resolvers and policy functions accept these live strings
    // and writable error storage. The policy validates the supplied approval.
    let approved = unsafe {
        let home = cbm_workspace_home_dir();
        if options.approve_manifest {
            cbm_workspace_manifest_approve(
                cache,
                home,
                canonical_ptr,
                reason.as_mut_ptr().cast(),
                reason.len(),
            )
        } else {
            cbm_workspace_grant_add(
                cache,
                home,
                canonical_ptr,
                options.approve_sensitive,
                options.approve_broad,
                reason.as_mut_ptr().cast(),
                reason.len(),
            )
        }
    };
    if !approved {
        let reason = c_bytes(&reason);
        let fallback = if options.approve_manifest {
            b"manifest not approvable".as_slice()
        } else {
            b"not an allowable root"
        };
        path_message(
            &mut err,
            b"refused: ",
            if reason.is_empty() { fallback } else { reason },
        );
        return 1;
    }
    if options.approve_manifest {
        path_message(&mut out, b"manifest approved for ", c_bytes(&canonical));
        let _ = out.write_all(b"note: editing .cbmpathwhitelist lapses this approval and it must be granted again.\n");
    } else {
        path_message(&mut out, b"allowed root recorded: ", c_bytes(&canonical));
        let _ = out.write_all(b"note: with at least one root recorded, indexing is now confined to the recorded roots.\n");
    }
    0
}

pub(super) fn c_bytes(buffer: &[u8]) -> &[u8] {
    CStr::from_bytes_until_nul(buffer).map_or(&[], CStr::to_bytes)
}

fn path_message(mut stream: impl Write, prefix: &[u8], path: &[u8]) {
    let _ = stream.write_all(prefix);
    let _ = stream.write_all(path);
    let _ = stream.write_all(b"\n");
}

unsafe extern "C" {
    fn cbm_runtime_getenv(name: *const c_char) -> *const c_char;
    fn cbm_now_ms() -> u64;
}

#[unsafe(no_mangle)]
extern "C" fn cbm_rust_startup_timeout_ms() -> u32 {
    // SAFETY: the name is a static C string; the native lookup returns a
    // NUL-terminated value or NULL.
    let raw = unsafe { cbm_runtime_getenv(c"CBM_STARTUP_TIMEOUT_MS".as_ptr()) };
    let value = if raw.is_null() {
        &[]
    } else {
        // SAFETY: the lookup guarantees the live C string.
        unsafe { CStr::from_ptr(raw) }.to_bytes()
    };
    super::options::startup_timeout(value)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_semver_newer(
    candidate: *const c_char,
    active: *const c_char,
) -> bool {
    if candidate.is_null() || active.is_null() {
        return false;
    }
    // SAFETY: caller supplies two readable NUL-terminated strings.
    let (candidate, active) =
        unsafe { (CStr::from_ptr(candidate), CStr::from_ptr(active)) };
    super::options::semver_newer(candidate.to_bytes(), active.to_bytes())
}

#[unsafe(no_mangle)]
extern "C" fn cbm_rust_main_deadline_after(timeout_ms: u32) -> u64 {
    // SAFETY: native monotonic clock is available without setup.
    unsafe { cbm_now_ms() }.saturating_add(u64::from(timeout_ms))
}

#[repr(C)]
struct SystemInfo {
    total_cores: libc::c_int,
    perf_cores: libc::c_int,
    total_ram: usize,
}

unsafe extern "C" {
    fn cbm_cli_set_version(version: *const c_char);
    fn cbm_profile_init();
    fn cbm_profile_enable();
    fn cbm_log_init_for_process(quiet: bool, worker: bool);
    fn cbm_system_info() -> SystemInfo;
    fn cbm_mem_ram_fraction_for_total(total: usize) -> f64;
    fn cbm_mem_init(fraction: f64);
    fn cbm_mem_init_with_cap(fraction: f64, cap: usize);
    fn cbm_index_worker_memory_budget_bytes() -> usize;
    fn cbm_rust_test_impact_cli(
        argc: libc::c_int,
        argv: *mut *mut c_char,
        out: *mut libc::FILE,
        err: *mut libc::FILE,
    ) -> libc::c_int;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_init_diagnostics(
    version: *const c_char,
    quiet: bool,
    worker: bool,
) {
    // SAFETY: native entry supplies the static version string and calls before threads start.
    unsafe {
        cbm_cli_set_version(version);
        cbm_profile_init();
        cbm_log_init_for_process(quiet, worker);
    }
}

/// A C argv for a command that reads its own arguments. It is leaked:
/// the commands keep pointers into it, and each runs once per process.
fn c_argv(args: &[OsString]) -> (libc::c_int, *mut *mut c_char) {
    let argv: Vec<*mut c_char> = args
        .iter()
        .filter_map(c_string)
        .map(CString::into_raw)
        .chain([std::ptr::null_mut()])
        .collect();
    ((argv.len() - 1) as libc::c_int, argv.leak().as_mut_ptr())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_handle_subcommand(
    argc: libc::c_int,
    argv: *mut *mut c_char,
    project_locks: *mut libc::c_void,
    maintenance: *mut libc::c_void,
    out: *mut libc::FILE,
    err: *mut libc::FILE,
) -> libc::c_int {
    use crate::args::Parsed;

    if argc <= 0 || argv.is_null() || out.is_null() || err.is_null() {
        return -1;
    }
    // SAFETY: native entry supplies its live coordination objects;
    // initialize the process memory cap before the command.
    let run_cli = |argc, argv| unsafe {
        cbm_mem_init_with_cap(
            cbm_mem_ram_fraction_for_total(cbm_system_info().total_ram),
            cbm_index_worker_memory_budget_bytes(),
        );
        crate::tool_cli::run::run_cli(argc, argv, project_locks, maintenance)
    };
    let Some(invocation) = super::process::current() else {
        // The index worker: `mori cli --index-worker ...`, which the role
        // check matched exactly.
        if argc < 3 {
            return -1;
        }
        // SAFETY: the worker argv holds at least `mori cli --index-worker`.
        return run_cli(argc - 2, unsafe { argv.add(2) });
    };
    if invocation.profile {
        // SAFETY: runtime profiling may be enabled during startup.
        unsafe { cbm_profile_enable() };
    }
    match &invocation.command {
        Parsed::Cli(args) => {
            let (argc, argv) = c_argv(args);
            run_cli(argc, argv)
        }
        Parsed::AllowRoot(options) => allow_root(options, out, err),
        Parsed::TestImpact(args) => {
            let (argc, argv) = c_argv(args);
            // SAFETY: the command requires memory initialization first,
            // and the leaked argv and the streams remain live.
            unsafe {
                cbm_mem_init(cbm_mem_ram_fraction_for_total(
                    cbm_system_info().total_ram,
                ));
                cbm_rust_test_impact_cli(argc, argv, out, err)
            }
        }
        Parsed::Install { dry_run } => crate::install::install(*dry_run),
        Parsed::Uninstall(options) => crate::install::uninstall(options),
        Parsed::Update { dry_run } => crate::install::update(*dry_run),
        Parsed::Config(command) => crate::config_cli::command(command),
        Parsed::Serve { .. }
        | Parsed::Daemon { .. }
        | Parsed::Dev(_)
        | Parsed::Ui(_) => -1,
    }
}

unsafe extern "C" {
    fn cbm_daemon_process_role_requires_client(
        role: crate::startup::ProcessRole,
    ) -> bool;
    fn cbm_hook_augment_invocation_supported(
        event: *const c_char,
        dialect: *const c_char,
    ) -> bool;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_report_client_failure(
    role: crate::startup::ProcessRole,
    detail: *const c_char,
    out: *mut libc::FILE,
    err: *mut libc::FILE,
) {
    if detail.is_null() || out.is_null() || err.is_null() {
        return;
    }
    // SAFETY: C passes an initialized failure string and open streams.
    let detail = unsafe { CStr::from_ptr(detail) }.to_bytes();
    // SAFETY: the role comes from the native process role classifier.
    if unsafe { cbm_daemon_process_role_requires_client(role) } {
        let mut out = Stream(out);
        let _ = out.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32001,\"message\":\"");
        let _ = out.write_all(&super::frontend::escape_failure(detail));
        let _ = out.write_all(b"\"}}\n");
        let _ = out.flush();
    }
    path_message(Stream(err), b"mori: ", detail);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_hook_options(
    argc: libc::c_int,
    argv: *const *mut c_char,
    event: *mut *const c_char,
    dialect: *mut *const c_char,
) -> bool {
    if argv.is_null() || event.is_null() || dialect.is_null() || argc < 0 {
        return false;
    }
    // SAFETY: native entry supplies writable optional output slots.
    unsafe {
        crate::ffi_output::write(event, std::ptr::null());
        crate::ffi_output::write(dialect, std::ptr::null());
    }
    // SAFETY: argc bounds the original process arguments.
    let slots = unsafe { std::slice::from_raw_parts(argv, argc as usize) };
    // SAFETY: the native process arguments are live and NUL-terminated.
    let args: Vec<&[u8]> =
        unsafe { crate::startup::argv_bytes(argc, argv) }.collect();
    let Some((event_index, dialect_index)) =
        super::frontend::hook_options(&args)
    else {
        return false;
    };
    let event_value = event_index
        .and_then(|i| slots.get(i))
        .map_or(std::ptr::null(), |p| p.cast_const());
    let dialect_value = dialect_index
        .and_then(|i| slots.get(i))
        .map_or(std::ptr::null(), |p| p.cast_const());
    // SAFETY: the caller owns the live original argv and output pointers.
    unsafe {
        crate::ffi_output::write(event, event_value);
        crate::ffi_output::write(dialect, dialect_value);
        cbm_hook_augment_invocation_supported(event_value, dialect_value)
    }
}
