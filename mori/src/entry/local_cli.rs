//! Local one-shot command admission, coordination, and release order.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::Write;
use std::ptr;

use super::ffi::Stream;
use super::identity::BuildIdentity;

type Handle = *mut c_void;

unsafe extern "C" {
    fn cbm_cli_progress_enabled(requested: bool, quiet: bool, tty: bool)
    -> bool;
    fn cbm_entry_daemon_endpoint_new() -> Handle;
    fn cbm_entry_daemon_endpoint_free(endpoint: Handle);
    fn cbm_project_lock_manager_new(endpoint: Handle) -> Handle;
    fn cbm_rust_resolve_executable(
        argv0: *const c_char,
        out: *mut c_char,
    ) -> bool;
    fn cbm_entry_build_identity(identity: *mut BuildIdentity) -> c_int;
    fn cbm_rust_build_identity_status_name(status: c_int) -> *const c_char;
    fn cbm_daemon_ipc_validation_detail() -> *const c_char;
    fn cbm_http_server_set_binary_path(path: *const c_char);
    fn cbm_rust_local_transition_acquire(
        endpoint: Handle,
        feedback: *mut libc::FILE,
        transition: *mut Handle,
    ) -> c_int;
    fn cbm_daemon_ipc_local_transition_seal_legacy(transition: Handle) -> c_int;
    fn cbm_daemon_ipc_local_transition_begin_work(transition: Handle) -> bool;
    fn cbm_entry_handle_subcommand(
        argc: c_int,
        argv: *mut *mut c_char,
        project_locks: Handle,
    ) -> c_int;
    fn cbm_rust_project_lock_manager_close(manager: *mut Handle) -> bool;
    fn cbm_rust_local_transition_close(transition: *mut Handle) -> bool;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_run_local_cli(
    argc: c_int,
    argv: *mut *mut c_char,
    err: *mut libc::FILE,
) -> c_int {
    if argc <= 0 || argv.is_null() || err.is_null() {
        return 1;
    }
    let mut err_stream = Stream(err);
    let given = |flag: &str| {
        matches!(
            super::process::current().map(|invocation| &invocation.command),
            Some(crate::args::Parsed::Cli(args))
                if args.iter().any(|arg| arg == flag)
        )
    };
    // SAFETY: native progress selection accepts boolean flags and isatty
    // accepts stderr's descriptor.
    let feedback = if unsafe {
        cbm_cli_progress_enabled(
            given("--progress"),
            given("--quiet"),
            libc::isatty(2) != 0,
        )
    } {
        let _ =
            err_stream.write_all(b"Preparing one-shot local CBM command...\n");
        let _ = err_stream.flush();
        err
    } else {
        ptr::null_mut()
    };
    // SAFETY: native constructors return owned handles or NULL, matching the C caller's contract.
    let (endpoint, mut project_locks) = unsafe {
        let endpoint = cbm_entry_daemon_endpoint_new();
        if endpoint.is_null() {
            (endpoint, ptr::null_mut())
        } else {
            (endpoint, cbm_project_lock_manager_new(endpoint))
        }
    };
    let mut transition = ptr::null_mut();
    // SAFETY: native structs are C layout; zeroing them is valid prior to initialization.
    let mut identity: BuildIdentity = unsafe { std::mem::zeroed() };
    let mut executable = [0u8; 4096];
    // SAFETY: this closure only borrows the live native coordination handles and argv.
    // Every early return still passes through ordered native cleanup below.
    let exit = unsafe {
        (|| {
            let failure = if endpoint.is_null() {
                c"endpoint".as_ptr()
            } else if project_locks.is_null() {
                c"project-locks".as_ptr()
            } else if !cbm_rust_resolve_executable(
                *argv,
                executable.as_mut_ptr().cast(),
            ) {
                c"executable-path".as_ptr()
            } else {
                let status = cbm_entry_build_identity(&mut identity);
                if status == 0 {
                    ptr::null()
                } else {
                    cbm_rust_build_identity_status_name(status)
                }
            };
            if !failure.is_null() {
                let why = cbm_daemon_ipc_validation_detail();
                let _ = err_stream.write_all(
                    b"mori: secure CLI coordination could not be created (",
                );
                let _ = err_stream.write_all(CStr::from_ptr(failure).to_bytes());
                let _ = err_stream.write_all(b")");
                if !why.is_null() && *why != 0 {
                    let _ = err_stream.write_all(b": ");
                    let _ = err_stream.write_all(CStr::from_ptr(why).to_bytes());
                }
                let _ = err_stream.write_all(b"\n");
                return 1;
            }
            cbm_http_server_set_binary_path(executable.as_ptr().cast());
            let status = cbm_rust_local_transition_acquire(
                endpoint,
                feedback,
                &mut transition,
            );
            if status != 1 || transition.is_null() {
                if status == 0 {
                    let _ = err_stream.write_all(b"mori: CLI startup coordination stayed busy for 120 seconds. Either another CBM command is still running, or a previous one was force-killed and the operating system has not released its lock yet. Check for running CBM processes; if there are none, retry shortly.\n");
                } else {
                    let _ = err_stream.write_all(b"mori: CLI startup coordination could not be verified safely; retry after active CBM sessions exit\n");
                }
                return 1;
            }
            let seal = cbm_daemon_ipc_local_transition_seal_legacy(transition);
            if seal != 1 {
                let _ = err_stream.write_all(b"mori: CBM CLI could not start because a pre-coordination or unverified CBM generation is active; close all CBM sessions and commands, then retry\n");
                return 1;
            }
            if !cbm_daemon_ipc_local_transition_begin_work(transition) {
                let _ = err_stream.write_all(b"mori: CLI startup coordination could not enter local work safely\n");
                return 1;
            }
            let result = cbm_entry_handle_subcommand(argc, argv, project_locks);
            if result < 0 { 1 } else { result }
        })()
    };
    // SAFETY: each handle is owned here and released once.
    let cleanup_ok = unsafe {
        let project_ok = cbm_rust_project_lock_manager_close(&mut project_locks);
        let transition_ok = cbm_rust_local_transition_close(&mut transition);
        cbm_entry_daemon_endpoint_free(endpoint);
        project_ok && transition_ok
    };
    if !cleanup_ok {
        let _ = err_stream.write_all(b"mori: CLI coordination cleanup failed\n");
        1
    } else {
        exit
    }
}

#[repr(C)]
struct WorkerInvocation {
    expected_build_fingerprint: *const c_char,
    args_json: *const c_char,
    response_out: *const c_char,
    single_thread: bool,
    marker_file: *const c_char,
    quarantine_file: *const c_char,
    memory_budget_bytes: usize,
    publish_fence_file: *const c_char,
}

unsafe extern "C" {
    fn cbm_index_worker_parse_process_argv(
        argc: c_int,
        argv: *const *mut c_char,
        invocation: *mut WorkerInvocation,
    ) -> c_int;
    fn cbm_index_worker_argv_status_message(status: c_int) -> *const c_char;
    fn cbm_mcp_get_string_arg(
        args: *const c_char,
        key: *const c_char,
    ) -> *mut c_char;
    fn cbm_index_worker_log_begin(args: *const c_char, repo: *const c_char);
    fn cbm_entry_free(memory: *mut c_void);
    fn cbm_daemon_bootstrap_endpoint_new(
        runtime_parent: *const c_char,
    ) -> Handle;
    fn cbm_index_set_worker_role_options(
        worker: bool,
        response: *const c_char,
        single_thread: bool,
        marker: *const c_char,
        quarantine: *const c_char,
        budget: usize,
    );
    fn cbm_index_set_worker_publish_fence(fence: *const c_char);
    fn cbm_index_supervisor_mark_host();
    #[cfg(unix)]
    fn cbm_rust_worker_prepare_process_group() -> bool;
    #[cfg(unix)]
    fn cbm_rust_worker_containment_unavailable(why: *const c_char) -> !;
    #[cfg(unix)]
    fn cbm_entry_worker_test_descendant() -> bool;
    #[cfg(unix)]
    fn cbm_rust_worker_start_parent_watchdog(
        parent: libc::pid_t,
        stack: usize,
    ) -> bool;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_run_worker(
    argc: c_int,
    argv: *mut *mut c_char,
    parent: u32,
    err: *mut libc::FILE,
    stack: usize,
) -> c_int {
    let mut err = Stream(err);
    // SAFETY: the native worker parser validates its original live process argv and initializes invocation.
    let (invocation, status) = unsafe {
        let mut invocation: WorkerInvocation = std::mem::zeroed();
        let status =
            cbm_index_worker_parse_process_argv(argc, argv, &mut invocation);
        (invocation, status)
    };
    if status != 1 {
        let _ = err.write_all(b"CBM index worker could not start: ");
        // SAFETY: native status names are static NUL-terminated strings.
        let _ = err.write_all(
            unsafe {
                CStr::from_ptr(cbm_index_worker_argv_status_message(status))
            }
            .to_bytes(),
        );
        let _ = err.write_all(b"\n");
        return 1;
    }
    // SAFETY: the validated invocation contains live arguments. The native
    // JSON accessor transfers its allocated path string to the caller.
    unsafe {
        let repo =
            cbm_mcp_get_string_arg(invocation.args_json, c"repo_path".as_ptr());
        cbm_index_worker_log_begin(invocation.args_json, repo);
        cbm_entry_free(repo.cast());
    }
    // SAFETY: native constructors return owned handles or NULL.
    let (endpoint, mut project_locks) = unsafe {
        let endpoint = cbm_daemon_bootstrap_endpoint_new(ptr::null());
        if endpoint.is_null() {
            (endpoint, ptr::null_mut())
        } else {
            (endpoint, cbm_project_lock_manager_new(endpoint))
        }
    };
    let mut transition = ptr::null_mut();
    // SAFETY: native entry supplies the live invocation.
    // All native handles are released in order after the closure returns.
    let exit = unsafe {
        (|| {
            if project_locks.is_null() {
                let _ = err.write_all(b"CBM index worker could not start: project lock directory unavailable\n");
                return 1;
            }
            let status = cbm_rust_local_transition_acquire(
                endpoint,
                ptr::null_mut(),
                &mut transition,
            );
            if status != 1 || transition.is_null() {
                let _ = err.write_all(
                    b"CBM index worker could not start: local coordination ",
                );
                let _ = err.write_all(if status == 0 {
                    b"remained busy\n"
                } else {
                    b"could not be verified safely\n"
                });
                return 1;
            }
            let seal = cbm_daemon_ipc_local_transition_seal_legacy(transition);
            if seal != 1 {
                let _ = err.write_all(b"CBM index worker could not start: a pre-coordination or unverified CBM generation is active\n");
                return 1;
            }
            if !cbm_daemon_ipc_local_transition_begin_work(transition) {
                let _ = err.write_all(b"CBM index worker could not start: local coordination could not enter worker execution\n");
                return 1;
            }
            cbm_index_set_worker_role_options(
                true,
                invocation.response_out,
                invocation.single_thread,
                invocation.marker_file,
                invocation.quarantine_file,
                invocation.memory_budget_bytes,
            );
            cbm_index_set_worker_publish_fence(invocation.publish_fence_file);
            #[cfg(unix)]
            {
                if !cbm_rust_worker_prepare_process_group() {
                    cbm_rust_worker_containment_unavailable(
                        c"own process group not established".as_ptr(),
                    );
                }
                if parent <= 1 {
                    cbm_rust_worker_containment_unavailable(
                        c"no supervising parent at startup".as_ptr(),
                    );
                }
                if libc::getppid() as u32 != parent {
                    cbm_rust_worker_containment_unavailable(
                        c"parent changed since startup".as_ptr(),
                    );
                }
                if !cbm_entry_worker_test_descendant() {
                    cbm_rust_worker_containment_unavailable(
                        c"watchdog test descendant refused".as_ptr(),
                    );
                }
                if !cbm_rust_worker_start_parent_watchdog(
                    parent as libc::pid_t,
                    stack,
                ) {
                    cbm_rust_worker_containment_unavailable(
                        c"parent-death watchdog would not start".as_ptr(),
                    );
                }
            }
            #[cfg(windows)]
            let _ = (parent, stack);
            cbm_index_supervisor_mark_host();
            let result = cbm_entry_handle_subcommand(argc, argv, project_locks);
            if result < 0 { 1 } else { result }
        })()
    };
    // SAFETY: each handle is owned here and released once.
    let cleanup_ok = unsafe {
        let project_ok = cbm_rust_project_lock_manager_close(&mut project_locks);
        let transition_ok = cbm_rust_local_transition_close(&mut transition);
        cbm_entry_daemon_endpoint_free(endpoint);
        project_ok && transition_ok
    };
    if cleanup_ok { exit } else { 1 }
}
