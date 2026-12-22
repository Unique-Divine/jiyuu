//! Local one-shot command admission, coordination, and release order.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::Write;
use std::ptr;

use super::daemon_ctl::{Conflict, Status};
use super::ffi::{Stream, c_bytes};
use super::identity::BuildIdentity;

type Handle = *mut c_void;

unsafe extern "C" {
    fn cbm_cli_progress_enabled(requested: bool, quiet: bool, tty: bool)
    -> bool;
    fn cbm_entry_daemon_endpoint_new() -> Handle;
    fn cbm_entry_daemon_endpoint_free(endpoint: Handle);
    fn cbm_project_lock_manager_new(endpoint: Handle) -> Handle;
    fn cbm_version_cohort_manager_new(endpoint: Handle) -> Handle;
    fn cbm_rust_resolve_executable(
        argv0: *const c_char,
        out: *mut c_char,
    ) -> bool;
    fn cbm_entry_build_identity(identity: *mut BuildIdentity) -> c_int;
    fn cbm_rust_build_identity_status_name(status: c_int) -> *const c_char;
    fn cbm_daemon_ipc_validation_detail() -> *const c_char;
    fn cbm_http_server_set_binary_path(path: *const c_char);
    fn cbm_rust_main_deadline_after(timeout: u32) -> u64;
    fn cbm_version_cohort_acquire(
        manager: Handle,
        identity: *const BuildIdentity,
        deadline: u64,
        lease: *mut Handle,
        conflict: *mut Conflict,
    ) -> c_int;
    fn cbm_daemon_conflict_format(
        conflict: *const Conflict,
        out: *mut c_char,
        size: usize,
    ) -> bool;
    fn cbm_version_cohort_log_conflict(conflict: *const Conflict) -> bool;
    fn cbm_rust_conflict_remedy_probe(
        endpoint: Handle,
        identity: *const BuildIdentity,
        known: *const Status,
        out: *mut c_char,
        size: usize,
    );
    fn cbm_entry_local_maintenance_context_init(context: Handle);
    fn cbm_entry_local_command_cancel(context: Handle) -> bool;
    fn cbm_daemon_maintenance_monitor_start(
        manager: Handle,
        cancel: unsafe extern "C" fn(Handle) -> bool,
        context: Handle,
        exit_code: c_int,
        participant: *const c_char,
    ) -> Handle;
    fn cbm_rust_local_transition_acquire(
        endpoint: Handle,
        feedback: *mut libc::FILE,
        transition: *mut Handle,
    ) -> c_int;
    fn cbm_daemon_ipc_local_transition_seal_legacy(transition: Handle) -> c_int;
    fn cbm_version_cohort_log_uncoordinated_daemon(
        identity: *const BuildIdentity,
    ) -> bool;
    fn cbm_version_cohort_daemon_presence_under_transition(
        manager: Handle,
        endpoint: Handle,
        transition: Handle,
    ) -> c_int;
    fn cbm_daemon_ipc_local_transition_begin_work(transition: Handle) -> bool;
    fn cbm_entry_handle_subcommand(
        argc: c_int,
        argv: *mut *mut c_char,
        project_locks: Handle,
        maintenance: Handle,
    ) -> c_int;
    fn cbm_entry_local_maintenance_finish(
        monitor: *mut Handle,
        context: Handle,
        initialized: bool,
        participant: *const c_char,
    );
    fn cbm_rust_project_lock_manager_close(manager: *mut Handle) -> bool;
    fn cbm_rust_local_transition_close(transition: *mut Handle) -> bool;
    fn cbm_rust_version_cohort_close(
        lease: *mut Handle,
        manager: *mut Handle,
    ) -> bool;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_run_local_cli(
    argc: c_int,
    argv: *mut *mut c_char,
    maintenance: Handle,
    err: *mut libc::FILE,
) -> c_int {
    if argc <= 0 || argv.is_null() || maintenance.is_null() || err.is_null() {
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
    let (endpoint, mut project_locks, mut cohort_manager) = unsafe {
        let endpoint = cbm_entry_daemon_endpoint_new();
        if endpoint.is_null() {
            (endpoint, ptr::null_mut(), ptr::null_mut())
        } else {
            (
                endpoint,
                cbm_project_lock_manager_new(endpoint),
                cbm_version_cohort_manager_new(endpoint),
            )
        }
    };
    let mut cohort_lease = ptr::null_mut();
    let mut transition = ptr::null_mut();
    let mut monitor = ptr::null_mut();
    let mut initialized = false;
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
            } else if cohort_manager.is_null() {
                c"version-cohort".as_ptr()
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
            let mut conflict = std::mem::zeroed();
            let status = cbm_version_cohort_acquire(
                cohort_manager,
                &identity,
                cbm_rust_main_deadline_after(10000),
                &mut cohort_lease,
                &mut conflict,
            );
            if status != 0 {
                let mut message = [0u8; 512];
                let formatted = status == 1
                    && cbm_daemon_conflict_format(
                        &conflict,
                        message.as_mut_ptr().cast(),
                        message.len(),
                    );
                let mut remedy = [0u8; 640];
                if status == 1 {
                    cbm_version_cohort_log_conflict(&conflict);
                    cbm_rust_conflict_remedy_probe(
                        endpoint,
                        &identity,
                        ptr::null(),
                        remedy.as_mut_ptr().cast(),
                        remedy.len(),
                    );
                }
                let _ = err_stream.write_all(b"mori: ");
                let _ = err_stream.write_all(if formatted { c_bytes(&message) } else { b"CLI exact-build admission could not be verified; retry after active CBM operations exit" });
                if remedy[0] != 0 {
                    let _ = err_stream.write_all(b" ");
                    let _ = err_stream.write_all(c_bytes(&remedy));
                }
                let _ = err_stream.write_all(b"\n");
                return 1;
            }
            cbm_entry_local_maintenance_context_init(maintenance);
            initialized = true;
            monitor = cbm_daemon_maintenance_monitor_start(
                cohort_manager,
                cbm_entry_local_command_cancel,
                maintenance,
                1,
                c"CLI command".as_ptr(),
            );
            if monitor.is_null() {
                let _ = err_stream.write_all(
                    b"mori: CLI maintenance observer could not start safely\n",
                );
                return 1;
            }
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
                if seal == 0 {
                    cbm_version_cohort_log_uncoordinated_daemon(&identity);
                }
                let _ = err_stream.write_all(b"mori: CBM CLI could not start because a pre-coordination or unverified CBM generation is active; close all CBM sessions and commands, then retry\n");
                return 1;
            }
            let presence = cbm_version_cohort_daemon_presence_under_transition(
                cohort_manager,
                endpoint,
                transition,
            );
            if presence != 0 && presence != 1 {
                if presence == 2 {
                    cbm_version_cohort_log_uncoordinated_daemon(&identity);
                    let _ = err_stream.write_all(b"mori: CBM CLI could not start because an active pre-coordination or unverified CBM daemon is running. Close all CBM sessions and commands, then retry.\n");
                } else {
                    let _ = err_stream.write_all(b"mori: active daemon coordination could not be verified safely; retry after active CBM sessions exit\n");
                }
                return 1;
            }
            if !cbm_daemon_ipc_local_transition_begin_work(transition) {
                let _ = err_stream.write_all(b"mori: CLI startup coordination could not enter local work safely\n");
                return 1;
            }
            let result = cbm_entry_handle_subcommand(
                argc,
                argv,
                project_locks,
                maintenance,
            );
            if result < 0 { 1 } else { result }
        })()
    };
    // SAFETY: first join the observer, then release each independently owned
    // handle. The lifetime token must be the last one released.
    let cleanup_ok = unsafe {
        cbm_entry_local_maintenance_finish(
            &mut monitor,
            maintenance,
            initialized,
            c"CLI command".as_ptr(),
        );
        let project_ok = cbm_rust_project_lock_manager_close(&mut project_locks);
        let transition_ok = cbm_rust_local_transition_close(&mut transition);
        let cohort_ok = cbm_rust_version_cohort_close(
            &mut cohort_lease,
            &mut cohort_manager,
        );
        cbm_entry_daemon_endpoint_free(endpoint);
        project_ok && transition_ok && cohort_ok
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
    identity: *const BuildIdentity,
    parent: u32,
    maintenance: Handle,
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
    let (endpoint, mut project_locks, mut cohort_manager) = unsafe {
        let endpoint = cbm_daemon_bootstrap_endpoint_new(ptr::null());
        if endpoint.is_null() {
            (endpoint, ptr::null_mut(), ptr::null_mut())
        } else {
            (
                endpoint,
                cbm_project_lock_manager_new(endpoint),
                cbm_version_cohort_manager_new(endpoint),
            )
        }
    };
    let mut lease = ptr::null_mut();
    let mut transition = ptr::null_mut();
    let mut monitor = ptr::null_mut();
    let mut initialized = false;
    // SAFETY: native entry supplies the live identity, invocation and maintenance
    // storage. All native handles are released in order after the closure returns.
    let exit = unsafe {
        (|| {
            let mut conflict = std::mem::zeroed();
            let status = if project_locks.is_null() || cohort_manager.is_null() {
                4
            } else {
                cbm_version_cohort_acquire(
                    cohort_manager,
                    identity,
                    cbm_rust_main_deadline_after(10000),
                    &mut lease,
                    &mut conflict,
                )
            };
            if status != 0 {
                let mut message = [0u8; 512];
                let formatted = status == 1
                    && cbm_daemon_conflict_format(
                        &conflict,
                        message.as_mut_ptr().cast(),
                        message.len(),
                    );
                if status == 1 {
                    cbm_version_cohort_log_conflict(&conflict);
                }
                let _ = err.write_all(b"CBM index worker could not start: ");
                let _ = err.write_all(if formatted {
                    c_bytes(&message)
                } else {
                    b"exact-build admission failed"
                });
                let _ = err.write_all(b"\n");
                return 1;
            }
            cbm_entry_local_maintenance_context_init(maintenance);
            initialized = true;
            monitor = cbm_daemon_maintenance_monitor_start(
                cohort_manager,
                cbm_entry_local_command_cancel,
                maintenance,
                1,
                c"index worker".as_ptr(),
            );
            if monitor.is_null() {
                let _ = err.write_all(b"CBM index worker could not start: maintenance observer unavailable\n");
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
                if seal == 0 {
                    cbm_version_cohort_log_uncoordinated_daemon(identity);
                }
                let _ = err.write_all(b"CBM index worker could not start: a pre-coordination or unverified CBM generation is active\n");
                return 1;
            }
            let presence = cbm_version_cohort_daemon_presence_under_transition(
                cohort_manager,
                endpoint,
                transition,
            );
            if presence != 0 && presence != 1 {
                if presence == 2 {
                    cbm_version_cohort_log_uncoordinated_daemon(identity);
                }
                let _ = err.write_all(b"CBM index worker could not start: active daemon coordination could not be verified safely\n");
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
            let result = cbm_entry_handle_subcommand(
                argc,
                argv,
                project_locks,
                maintenance,
            );
            if result < 0 { 1 } else { result }
        })()
    };
    // SAFETY: observe cleanup order, keeping cohort lifetime until the worker's
    // transition and project locks have been released.
    let cleanup_ok = unsafe {
        cbm_entry_local_maintenance_finish(
            &mut monitor,
            maintenance,
            initialized,
            c"index worker".as_ptr(),
        );
        let project_ok = cbm_rust_project_lock_manager_close(&mut project_locks);
        let transition_ok = cbm_rust_local_transition_close(&mut transition);
        let cohort_ok =
            cbm_rust_version_cohort_close(&mut lease, &mut cohort_manager);
        cbm_entry_daemon_endpoint_free(endpoint);
        project_ok && transition_ok && cohort_ok
    };
    if cleanup_ok { exit } else { 1 }
}
