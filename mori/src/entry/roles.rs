//! Dispatch the authenticated native daemon, worker, and frontend roles.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::Write;
use std::ptr;
use std::sync::atomic::{AtomicI32, Ordering};

use super::daemon_ctl::{
    BootstrapConfig, BootstrapResult, Conflict, ConnectResult, Status,
};
use super::ffi::{Stream, c_bytes};
use super::identity::BuildIdentity;
use super::signals::SHUTDOWN;
use crate::startup::ProcessRole;

type Handle = *mut c_void;

#[repr(C)]
struct HostConfig {
    endpoint: Handle,
    identity: BuildIdentity,
    executable_path: *const c_char,
    stop_requested: *mut AtomicI32,
    permanent: bool,
}

#[repr(C)]
struct FrontendConfig {
    bootstrap: BootstrapConfig,
    session_root: *const c_char,
    allowed_root: *const c_char,
    tool_profile: c_int,
    ui_update_mask: u8,
    ui_enabled: bool,
    ui_port: c_int,
}

unsafe extern "C" {
    static CBM_EMBEDDED_FILE_COUNT: c_int;
    fn cbm_mcp_parse_tool_profile_args(
        argc: c_int,
        argv: *const *mut c_char,
        profile: *mut c_int,
    ) -> c_int;
    fn cbm_rust_hook_options(
        argc: c_int,
        argv: *const *mut c_char,
        event: *mut *const c_char,
        dialect: *mut *const c_char,
    ) -> bool;
    fn cbm_rust_prepare_hook(
        event: *const c_char,
        dialect: *const c_char,
    ) -> bool;
    fn cbm_entry_handle_subcommand(
        argc: c_int,
        argv: *mut *mut c_char,
        project_locks: Handle,
        maintenance: Handle,
    ) -> c_int;
    fn cbm_rust_run_local_cli(
        argc: c_int,
        argv: *mut *mut c_char,
        maintenance: Handle,
        err: *mut libc::FILE,
    ) -> c_int;
    fn cbm_rust_resolve_executable(
        argv0: *const c_char,
        out: *mut c_char,
    ) -> bool;
    fn cbm_entry_build_identity(identity: *mut BuildIdentity) -> c_int;
    fn cbm_rust_build_identity_status_name(status: c_int) -> *const c_char;
    fn cbm_daemon_ipc_validation_detail() -> *const c_char;
    fn cbm_http_server_set_binary_path(path: *const c_char);
    fn cbm_entry_daemon_endpoint_new() -> Handle;
    fn cbm_entry_daemon_endpoint_free(endpoint: Handle);
    fn cbm_rust_report_client_failure(
        role: ProcessRole,
        detail: *const c_char,
        out: *mut libc::FILE,
        err: *mut libc::FILE,
    );
    fn cbm_rust_run_daemon_ctl(
        argc: c_int,
        argv: *const *mut c_char,
        endpoint: Handle,
        identity: *const BuildIdentity,
        executable: *const c_char,
        out: *mut libc::FILE,
        err: *mut libc::FILE,
    ) -> c_int;
    fn cbm_rust_setup_signal_handlers();
    fn cbm_daemon_host_run(config: *const HostConfig) -> c_int;
    fn cbm_entry_hook_build_seam(
        role: ProcessRole,
        identity: *mut BuildIdentity,
    );
    fn cbm_version_cohort_manager_new(endpoint: Handle) -> Handle;
    fn cbm_version_cohort_acquire(
        manager: Handle,
        identity: *const BuildIdentity,
        deadline: u64,
        lease: *mut Handle,
        conflict: *mut Conflict,
    ) -> c_int;
    fn cbm_rust_main_deadline_after(timeout: u32) -> u64;
    fn cbm_rust_startup_timeout_ms() -> u32;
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
    fn cbm_rust_hook_report_daemon(
        reason: c_int,
        dialect: *const c_char,
        out: *mut libc::FILE,
        err: *mut libc::FILE,
    );
    fn cbm_rust_version_cohort_close(
        lease: *mut Handle,
        manager: *mut Handle,
    ) -> bool;
    fn cbm_daemon_runtime_client_connect(
        endpoint: *const c_void,
        identity: *const c_void,
        timeout: u32,
        result: *mut ConnectResult,
    ) -> Handle;
    fn cbm_rust_run_hook_frontend(
        client: Handle,
        event: *const c_char,
        dialect: *const c_char,
        out: *mut libc::FILE,
    ) -> c_int;
    fn cbm_daemon_runtime_client_close(client: Handle, timeout: u32) -> bool;
    fn cbm_entry_client_bootstrap_with_upgrade(
        config: *const BootstrapConfig,
        result: *mut BootstrapResult,
        report: bool,
    ) -> c_int;
    fn cbm_rust_session_context(
        preferred: *const c_char,
        root: *mut c_char,
        allowed: *mut c_char,
        allowed_ptr: *mut *const c_char,
    ) -> bool;
    fn cbm_daemon_application_client_set_context(
        client: Handle,
        root: *const c_char,
        allowed: *const c_char,
        profile: c_int,
        event: *const c_char,
        dialect: *const c_char,
        timeout: u32,
    ) -> c_int;
    fn cbm_mcp_tool_profile_allows_http(profile: c_int) -> bool;
    fn cbm_rust_parse_ui_flags(
        argc: c_int,
        argv: *const *mut c_char,
        enabled: *mut bool,
        port: *mut c_int,
        explicit: *mut bool,
    ) -> u8;
    fn cbm_daemon_application_client_set_ui_config(
        client: Handle,
        mask: u8,
        enabled: bool,
        port: c_int,
        timeout: u32,
    ) -> c_int;
    fn cbm_daemon_frontend_mcp_run(
        client: Handle,
        manager: Handle,
        config: *const FrontendConfig,
        input: *mut libc::FILE,
        output: *mut libc::FILE,
    ) -> c_int;
    fn cbm_rust_run_worker(
        argc: c_int,
        argv: *mut *mut c_char,
        identity: *const BuildIdentity,
        parent: u32,
        maintenance: Handle,
        err: *mut libc::FILE,
        stack: usize,
    ) -> c_int;
    #[cfg(unix)]
    fn cbm_rust_client_start_parent_watchdog(
        parent: libc::pid_t,
        stack: usize,
    ) -> bool;
    #[cfg(windows)]
    fn cbm_rust_client_start_parent_watchdog(parent: u32, stack: usize) -> bool;
    #[cfg(windows)]
    fn cbm_hook_augment_arm_deadline();
}

unsafe fn borrowed_bytes<'a>(value: *const c_char) -> &'a [u8] {
    if value.is_null() {
        return &[];
    }
    // SAFETY: only called with live native NUL-terminated process metadata.
    unsafe { CStr::from_ptr(value) }.to_bytes()
}

fn nonnegative(result: c_int) -> c_int {
    if result < 0 { 1 } else { result }
}

struct Frontend {
    endpoint: Handle,
    identity: BuildIdentity,
    cohort_manager: Handle,
    cohort_lease: Handle,
    input: *mut libc::FILE,
    out: Stream,
    err: Stream,
}

impl Frontend {
    fn cleanup(&mut self) -> bool {
        // SAFETY: these native handles are owned by this frontend.
        unsafe {
            cbm_entry_daemon_endpoint_free(self.endpoint);
            self.endpoint = ptr::null_mut();
            cbm_rust_version_cohort_close(
                &mut self.cohort_lease,
                &mut self.cohort_manager,
            )
        }
    }

    fn admit(&mut self, hook: bool, dialect: *const c_char) -> bool {
        // SAFETY: native cohort acquisition initializes the conflict and lease outputs.
        let (status, conflict) = unsafe {
            crate::ffi_output::rows(std::slice::from_ref(&self.identity));
            self.cohort_manager = cbm_version_cohort_manager_new(self.endpoint);
            let mut conflict = std::mem::zeroed();
            let status = if self.cohort_manager.is_null() {
                4
            } else {
                cbm_version_cohort_acquire(
                    self.cohort_manager,
                    &self.identity,
                    cbm_rust_main_deadline_after(if hook {
                        1500
                    } else {
                        cbm_rust_startup_timeout_ms()
                    }),
                    &mut self.cohort_lease,
                    &mut conflict,
                )
            };
            (status, conflict)
        };
        if status == 0 {
            return true;
        }
        let mut message = [0u8; 512];
        let mut remedy = [0u8; 640];
        // SAFETY: the conflict was initialized by native acquisition when status is conflict.
        let formatted = unsafe {
            let formatted = status == 1
                && cbm_daemon_conflict_format(
                    &conflict,
                    message.as_mut_ptr().cast(),
                    message.len(),
                );
            if status == 1 {
                cbm_version_cohort_log_conflict(&conflict);
                if !hook {
                    cbm_rust_conflict_remedy_probe(
                        self.endpoint,
                        &self.identity,
                        ptr::null(),
                        remedy.as_mut_ptr().cast(),
                        remedy.len(),
                    );
                }
            }
            formatted
        };
        let _ = self.err.write_all(b"mori: ");
        let _ = self.err.write_all(if formatted {
            c_bytes(&message)
        } else {
            b"client exact-build admission failed"
        });
        if remedy[0] != 0 {
            let _ = self.err.write_all(b" ");
            let _ = self.err.write_all(c_bytes(&remedy));
        }
        let _ = self.err.write_all(b"\n");
        if hook && status == 1 {
            // SAFETY: dialect is a borrowed original argv value, and streams remain open.
            unsafe {
                cbm_rust_hook_report_daemon(1, dialect, self.out.0, self.err.0)
            };
        }
        // SAFETY: the native cohort owns its slots and endpoint remains live until release.
        unsafe {
            cbm_rust_version_cohort_close(
                &mut self.cohort_lease,
                &mut self.cohort_manager,
            );
            cbm_entry_daemon_endpoint_free(self.endpoint);
        }
        false
    }

    fn hook(&mut self, event: *const c_char, dialect: *const c_char) -> c_int {
        // SAFETY: native connect initializes its output and may transfer a live client.
        let (client, connection) = unsafe {
            let mut connection: ConnectResult = std::mem::zeroed();
            let client = cbm_daemon_runtime_client_connect(
                self.endpoint,
                (&self.identity as *const BuildIdentity).cast(),
                250,
                &mut connection,
            );
            cbm_entry_daemon_endpoint_free(self.endpoint);
            self.endpoint = ptr::null_mut();
            (client, connection)
        };
        if client.is_null() {
            if connection.status == 2 {
                let mut detail = [0u8; 512];
                // SAFETY: native connect initialized the conflict and the buffer is writable.
                if unsafe {
                    cbm_daemon_conflict_format(
                        &connection.conflict,
                        detail.as_mut_ptr().cast(),
                        detail.len(),
                    )
                } {
                    let _ = self.err.write_all(b"mori: ");
                    let _ = self.err.write_all(c_bytes(&detail));
                    let _ = self.err.write_all(b"\n");
                }
                // SAFETY: the original dialect and streams remain live.
                unsafe {
                    cbm_rust_hook_report_daemon(
                        1, dialect, self.out.0, self.err.0,
                    )
                };
            } else {
                // SAFETY: the original dialect and streams remain live.
                unsafe {
                    cbm_rust_hook_report_daemon(
                        0, dialect, self.out.0, self.err.0,
                    )
                };
            }
        } else {
            // SAFETY: the native frontend borrows the live client and original argv strings.
            unsafe {
                #[cfg(windows)]
                cbm_hook_augment_arm_deadline();
                cbm_rust_run_hook_frontend(client, event, dialect, self.out.0);
                cbm_daemon_runtime_client_close(client, 250);
            }
        }
        // SAFETY: the cohort slot remains live until native release completes.
        unsafe {
            cbm_rust_version_cohort_close(
                &mut self.cohort_lease,
                &mut self.cohort_manager,
            )
        };
        0
    }

    fn mcp(
        &mut self,
        argc: c_int,
        argv: *mut *mut c_char,
        executable: *const c_char,
        profile: c_int,
        parent: u32,
        stack: usize,
    ) -> c_int {
        // SAFETY: native runtime timeout lookup is valid after settings initialization.
        let timeout = unsafe { cbm_rust_startup_timeout_ms() };
        let bootstrap = BootstrapConfig {
            role: ProcessRole::McpClient,
            endpoint: self.endpoint,
            identity: (&self.identity as *const BuildIdentity).cast(),
            executable_path: executable,
            connect_timeout_ms: 1000,
            startup_timeout_ms: timeout,
            spawn_permanent: false,
        };
        // SAFETY: the configuration borrows native state and bootstrap initializes the result.
        let (result, status) = unsafe {
            let mut result: BootstrapResult = std::mem::zeroed();
            crate::ffi_output::rows(std::slice::from_ref(&bootstrap));
            let status = cbm_entry_client_bootstrap_with_upgrade(
                &bootstrap,
                &mut result,
                true,
            );
            (result, status)
        };
        if status != 2 || result.client.is_null() {
            let message = c_bytes(&result.message);
            let message = if message.is_empty() {
                b"CBM daemon connection failed before the session was established".as_slice()
            } else {
                message
            };
            let mut detail = Vec::from(message);
            let remedy = c_bytes(&result.remedy);
            if !remedy.is_empty() {
                detail.push(b' ');
                detail.extend_from_slice(remedy);
            }
            detail.truncate(1152);
            detail.push(0);
            crate::ffi_output::bytes(&detail);
            // SAFETY: the error string and output streams remain live throughout the report.
            unsafe {
                cbm_rust_report_client_failure(
                    ProcessRole::McpClient,
                    detail.as_ptr().cast(),
                    self.out.0,
                    self.err.0,
                )
            };
            self.cleanup();
            return 1;
        }
        let client = result.client;
        let mut root = [0u8; 4096];
        let mut allowed = [0u8; 4096];
        let mut allowed_ptr = ptr::null();
        // SAFETY: native context resolution writes into the two live PATH_CAP buffers.
        let context_ok = unsafe {
            cbm_rust_session_context(
                ptr::null(),
                root.as_mut_ptr().cast(),
                allowed.as_mut_ptr().cast(),
                &mut allowed_ptr,
            ) && cbm_daemon_application_client_set_context(
                client,
                root.as_ptr().cast(),
                allowed_ptr,
                profile,
                ptr::null(),
                ptr::null(),
                timeout,
            ) == 1
        };
        let mut enabled = false;
        let mut port = 0;
        let mut mask = 0;
        let prepared = if !context_ok {
            let _ = self
                .err
                .write_all(b"mori: daemon session context was rejected\n");
            false
        } else {
            // SAFETY: the profile was validated by the native parser before admission.
            let allows_ui = unsafe { cbm_mcp_tool_profile_allows_http(profile) };
            if allows_ui {
                let mut explicit = false;
                // SAFETY: argc/argv are the original live process arguments.
                mask = unsafe {
                    cbm_rust_parse_ui_flags(
                        argc,
                        argv,
                        &mut enabled,
                        &mut port,
                        &mut explicit,
                    )
                };
                // SAFETY: UI updates take place only on the authenticated client.
                if mask != 0
                    && unsafe {
                        cbm_daemon_application_client_set_ui_config(
                            client, mask, enabled, port, timeout,
                        )
                    } != 1
                {
                    let _ = self.err.write_all(
                        b"mori: daemon UI configuration update failed\n",
                    );
                    false
                } else {
                    // SAFETY: native asset count is static.
                    if explicit && unsafe { CBM_EMBEDDED_FILE_COUNT } == 0 {
                        let _ = self.err.write_all(b"mori: --ui requested, but this binary was built without UI support; rebuild with `just build-ui`.\n");
                    }
                    true
                }
            } else {
                true
            }
        };
        if !prepared {
            // SAFETY: bootstrap transferred this live client to the frontend.
            unsafe { cbm_daemon_runtime_client_close(client, 5000) };
            self.cleanup();
            return 1;
        }
        // SAFETY: parent was captured before startup, and watchdog callback uses the native stack size.
        let watchdog =
            unsafe { cbm_rust_client_start_parent_watchdog(parent as _, stack) };
        if !watchdog {
            let _ = self
                .err
                .write_all(b"mori: parent-death watchdog could not start\n");
            // SAFETY: the client remains owned by this frontend until the MCP loop starts.
            unsafe { cbm_daemon_runtime_client_close(client, 5000) };
            self.cleanup();
            return 1;
        }
        let config = FrontendConfig {
            bootstrap,
            session_root: root.as_ptr().cast(),
            allowed_root: allowed_ptr,
            tool_profile: profile,
            ui_update_mask: mask,
            ui_enabled: enabled,
            ui_port: port,
        };
        // SAFETY: install handlers before frontend threads start; config and
        // paths are live for the whole MCP run, which consumes the client.
        let result = unsafe {
            crate::ffi_output::rows(std::slice::from_ref(&config));
            cbm_rust_setup_signal_handlers();
            cbm_daemon_frontend_mcp_run(
                client,
                self.cohort_manager,
                &config,
                self.input,
                self.out.0,
            )
        };
        let cleanup_ok = self.cleanup();
        SHUTDOWN.store(1, Ordering::SeqCst);
        if cleanup_ok { nonnegative(result) } else { 1 }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_run_role(
    argc: c_int,
    argv: *mut *mut c_char,
    role: ProcessRole,
    parent: u32,
    maintenance: Handle,
    input: *mut libc::FILE,
    out: *mut libc::FILE,
    err: *mut libc::FILE,
    stack: usize,
) -> c_int {
    if argc < 1
        || argv.is_null()
        || input.is_null()
        || out.is_null()
        || err.is_null()
    {
        return 1;
    }
    let mut err_stream = Stream(err);
    let mut profile = 0;
    let hook = matches!(role, ProcessRole::HookClient);
    // SAFETY: native role parser receives its original live argv and writable profile.
    if matches!(role, ProcessRole::McpClient)
        && unsafe { cbm_mcp_parse_tool_profile_args(argc, argv, &mut profile) }
            != 0
    {
        let _ = err_stream.write_all(b"mori: --tool-profile requires the supported value 'analysis' or 'scout'\n");
        return 2;
    }
    let mut event = ptr::null();
    let mut dialect = ptr::null();
    // SAFETY: the hook preparation borrows the original argv and bounded stdin.
    if hook
        && !unsafe {
            cbm_rust_hook_options(argc, argv, &mut event, &mut dialect)
                && cbm_rust_prepare_hook(event, dialect)
        }
    {
        return 0;
    }
    if matches!(role, ProcessRole::Stateless) {
        // SAFETY: stateless commands need no native coordination handles.
        return nonnegative(unsafe {
            cbm_entry_handle_subcommand(
                argc,
                argv,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        });
    }
    if matches!(role, ProcessRole::LocalCli) {
        // SAFETY: the caller provides native maintenance storage for this role.
        return unsafe { cbm_rust_run_local_cli(argc, argv, maintenance, err) };
    }
    let mut executable = [0u8; 4096];
    // SAFETY: native entry argv[0] and PATH_CAP output remain live during resolution.
    if !unsafe {
        cbm_rust_resolve_executable(*argv, executable.as_mut_ptr().cast())
    } {
        let _ = err_stream.write_all(b"mori: exact executable identity could not be verified (executable-path)\n");
        return c_int::from(!hook);
    }
    // SAFETY: zero is valid for native build identity fields before initialization.
    let mut identity = unsafe { std::mem::zeroed() };
    // SAFETY: native build identity writes its complete result before returning success.
    let state = unsafe { cbm_entry_build_identity(&mut identity) };
    if state != 0 {
        let _ = err_stream.write_all(
            b"mori: exact executable identity could not be verified (",
        );
        // SAFETY: both native diagnostics are borrowed NUL-terminated strings.
        unsafe {
            let _ = err_stream.write_all(borrowed_bytes(
                cbm_rust_build_identity_status_name(state),
            ));
            let _ = err_stream.write_all(b")");
            let detail = borrowed_bytes(cbm_daemon_ipc_validation_detail());
            if !detail.is_empty() {
                let _ = err_stream.write_all(b" - ");
                let _ = err_stream.write_all(detail);
            }
        }
        let _ = err_stream.write_all(b"\n");
        return c_int::from(!hook);
    }
    // SAFETY: native HTTP path setter borrows this initialized executable string.
    unsafe { cbm_http_server_set_binary_path(executable.as_ptr().cast()) };
    if matches!(role, ProcessRole::Worker) {
        // SAFETY: the role worker receives its original arguments and live identity.
        return unsafe {
            cbm_rust_run_worker(
                argc,
                argv,
                &identity,
                parent,
                maintenance,
                err,
                stack,
            )
        };
    }
    // SAFETY: native endpoint creation transfers ownership or returns NULL.
    let endpoint = unsafe { cbm_entry_daemon_endpoint_new() };
    if endpoint.is_null() {
        let mut message =
            Vec::from(b"secure daemon endpoint could not be created".as_slice());
        // SAFETY: the validation detail is a live native C string or NULL.
        let why = unsafe { borrowed_bytes(cbm_daemon_ipc_validation_detail()) };
        if !why.is_empty() {
            message.extend_from_slice(b": ");
            message.extend_from_slice(why);
        }
        message.truncate(511);
        message.push(0);
        crate::ffi_output::bytes(&message);
        // SAFETY: the role and output streams belong to this process, and the message is NUL-terminated.
        unsafe {
            cbm_rust_report_client_failure(
                role,
                message.as_ptr().cast(),
                out,
                err,
            )
        };
        return 1;
    }
    if matches!(role, ProcessRole::DaemonCtl) {
        // SAFETY: control borrows the native identity and endpoint until it returns.
        return unsafe {
            let result = cbm_rust_run_daemon_ctl(
                argc,
                argv,
                endpoint,
                &identity,
                executable.as_ptr().cast(),
                out,
                err,
            );
            cbm_entry_daemon_endpoint_free(endpoint);
            result
        };
    }
    if matches!(role, ProcessRole::Daemon) {
        let config = HostConfig {
            endpoint,
            identity,
            executable_path: executable.as_ptr().cast(),
            stop_requested: ptr::addr_of!(SHUTDOWN).cast_mut(),
            permanent: argc == 3,
        };
        // SAFETY: install signal handlers before starting daemon threads;
        // the native host borrows this config until the complete generation exits.
        return unsafe {
            crate::ffi_output::rows(std::slice::from_ref(&config));
            cbm_rust_setup_signal_handlers();
            let result = cbm_daemon_host_run(&config);
            cbm_entry_daemon_endpoint_free(endpoint);
            c_int::from(result != 0)
        };
    }
    // SAFETY: the test-seam C adapter is inert in ordinary builds.
    unsafe { cbm_entry_hook_build_seam(role, &mut identity) };
    let mut frontend = Frontend {
        endpoint,
        identity,
        cohort_manager: ptr::null_mut(),
        cohort_lease: ptr::null_mut(),
        input,
        out: Stream(out),
        err: Stream(err),
    };
    if !frontend.admit(hook, dialect) {
        return c_int::from(!hook);
    }
    if hook {
        frontend.hook(event, dialect)
    } else {
        frontend.mcp(
            argc,
            argv,
            executable.as_ptr().cast(),
            profile,
            parent,
            stack,
        )
    }
}
