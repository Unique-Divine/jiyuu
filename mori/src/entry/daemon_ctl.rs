//! Native daemon control commands and their terminal output.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::Write;
use std::ptr;

use super::ffi::{Stream, c_bytes};
use super::identity::BuildIdentity;
use crate::startup::ProcessRole;

type Handle = *mut c_void;
const PROBE_MS: u32 = 3000;
const START_MS: u32 = 30000;
const STOP_MS: u32 = 10000;
const CONNECT_MS: u32 = 1000;
const CLOSE_MS: u32 = 5000;
const WITHOUT_UI: &[u8] = b"warning: this binary was built without UI support; --port/--open have no effect\n";

#[repr(C)]
pub(super) struct Status {
    pub(super) permanent: bool,
    pub(super) stopping: bool,
    pub(super) committed_clients: u16,
    pub(super) daemon_pid: u32,
    pub(super) client_count: u8,
    pub(super) client_pids: [u32; 8],
    pub(super) fingerprint: [u8; 65],
    pub(super) version: [u8; 12],
    pub(super) muted_endpoint_holder_pid: u64,
}

#[repr(C)]
struct StopResult {
    accepted: bool,
    busy: bool,
    committed_clients: u16,
    client_count: u8,
    client_pids: [u32; 8],
}

#[repr(C)]
pub(super) struct Conflict {
    status: c_int,
    active_version: [u8; 64],
    active_build: [u8; 65],
    requested_version: [u8; 64],
    requested_build: [u8; 65],
    active_cache: [u8; 65],
    requested_cache: [u8; 65],
}

#[repr(C)]
pub(super) struct ConnectResult {
    pub(super) status: c_int,
    pub(super) hello_status: c_int,
    pub(super) client_id: u64,
    pub(super) authenticated_process_id: u64,
    pub(super) muted_endpoint_holder_pid: u64,
    pub(super) conflict: Conflict,
    pub(super) message: [u8; 512],
}

#[repr(C)]
pub(super) struct BootstrapConfig {
    pub(super) role: ProcessRole,
    pub(super) endpoint: *const c_void,
    pub(super) identity: *const c_void,
    pub(super) executable_path: *const c_char,
    pub(super) connect_timeout_ms: u32,
    pub(super) startup_timeout_ms: u32,
    pub(super) spawn_permanent: bool,
}

#[repr(C)]
pub(super) struct BootstrapResult {
    pub(super) status: c_int,
    pub(super) client: Handle,
    pub(super) connect_result: ConnectResult,
    pub(super) daemon_spawned: bool,
    pub(super) message: [u8; 512],
    pub(super) remedy: [u8; 640],
}

#[repr(C)]
struct UiConfig {
    enabled: bool,
    port: c_int,
}

unsafe extern "C" {
    static CBM_EMBEDDED_FILE_COUNT: c_int;
    fn cbm_daemon_runtime_request_status(
        endpoint: *const c_void,
        identity: *const c_void,
        timeout: u32,
        status: *mut Status,
    ) -> bool;
    fn cbm_daemon_runtime_request_stop(
        endpoint: *const c_void,
        identity: *const c_void,
        timeout: u32,
        result: *mut StopResult,
    ) -> bool;
    fn cbm_daemon_runtime_client_connect(
        endpoint: *const c_void,
        identity: *const c_void,
        timeout: u32,
        result: *mut ConnectResult,
    ) -> Handle;
    fn cbm_daemon_runtime_client_close(client: Handle, timeout: u32) -> bool;
    fn cbm_ui_config_load(config: *mut UiConfig);
    fn cbm_ui_config_daemon_start_ui(
        config: *const UiConfig,
        requested_port: c_int,
        browser: bool,
        port: *mut c_int,
    ) -> bool;
    fn cbm_rust_set_client_context(
        client: Handle,
        preferred: *const c_char,
        profile: c_int,
        event: *const c_char,
        dialect: *const c_char,
        timeout: u32,
    ) -> bool;
    fn cbm_entry_daemon_ui_config_refused() -> bool;
    fn cbm_daemon_application_client_set_ui_config(
        client: Handle,
        mask: u8,
        enabled: bool,
        port: c_int,
        timeout: u32,
    ) -> c_int;

}

fn print_clients(out: &mut Stream, pids: &[u32; 8], count: u8, committed: u16) {
    let _ = writeln!(out, "  committed clients: {committed}");
    for pid in pids.iter().take(count.into()) {
        let _ = writeln!(out, "    - pid {pid}");
    }
    if committed > u16::from(count) {
        let _ = writeln!(
            out,
            "    - ({} more not listed)",
            committed - u16::from(count)
        );
    }
}

fn ui_supported() -> bool {
    // SAFETY: the immutable native asset count is initialized at link time.
    unsafe { CBM_EMBEDDED_FILE_COUNT > 0 }
}

fn ui_config() -> UiConfig {
    let mut config = UiConfig {
        enabled: false,
        port: 0,
    };
    // SAFETY: the loader receives its writable native-layout configuration.
    unsafe { cbm_ui_config_load(&mut config) };
    config
}

fn print_ui_config(out: &mut Stream) {
    if !ui_supported() {
        return;
    }
    let config = ui_config();
    if config.enabled {
        let _ = writeln!(
            out,
            "  ui: configured at http://127.0.0.1:{} (readiness not checked; `daemon start --open` verifies it)",
            config.port
        );
    } else {
        let _ = out.write_all(
            b"  ui: disabled (enable with `config set ui_enabled true`)\n",
        );
    }
}

fn print_status(out: &mut Stream, status: &Status, active: bool) -> c_int {
    if !active {
        if status.muted_endpoint_holder_pid != 0 {
            let pid = status.muted_endpoint_holder_pid;
            let _ = writeln!(
                out,
                "daemon: not responding (endpoint held by pid {pid})"
            );
            let _ = writeln!(
                out,
                "hint: that process holds the daemon endpoint but answered nothing; its runtime is likely dead. Terminate pid {pid}, then run `mori daemon start`."
            );
        } else {
            let _ = out.write_all(b"daemon: not running\nhint: `mori daemon start` keeps a daemon warm so CLI commands and hooks skip the per-command startup cost.\n");
        }
        return 1;
    }
    let lifetime = if status.permanent {
        "permanent"
    } else {
        "session-managed"
    };
    let _ = writeln!(
        out,
        "daemon: active ({lifetime})\n  pid: {}",
        status.daemon_pid
    );
    let _ = out.write_all(b"  build: ");
    let _ = out.write_all(c_bytes(&status.version));
    let _ = out.write_all(b" (");
    let fingerprint = c_bytes(&status.fingerprint);
    let _ = out.write_all(&fingerprint[..fingerprint.len().min(12)]);
    let _ = out.write_all(b"...)\n");
    if status.stopping {
        let _ = out.write_all(b"  state: stopping\n");
    }
    print_clients(
        out,
        &status.client_pids,
        status.client_count,
        status.committed_clients,
    );
    print_ui_config(out);
    0
}

struct Control {
    endpoint: *const c_void,
    identity: *const c_void,
    out: Stream,
    err: Stream,
}

impl Control {
    fn status(&self) -> (Status, bool) {
        // SAFETY: zero is valid for every native status field, and the
        // native request initializes the result using the live endpoint.
        unsafe {
            let mut status = std::mem::zeroed();
            let active = cbm_daemon_runtime_request_status(
                self.endpoint,
                self.identity,
                PROBE_MS,
                &mut status,
            );
            (status, active)
        }
    }

    fn stop(&mut self, status: &Status, active: bool) -> c_int {
        if !active {
            let _ = self
                .out
                .write_all(b"daemon: not running (nothing to stop)\n");
            return 0;
        }
        // SAFETY: the status request borrows these live native handles and initializes its result.
        let (result, answered) = unsafe {
            let mut result = std::mem::zeroed();
            let answered = cbm_daemon_runtime_request_stop(
                self.endpoint,
                self.identity,
                STOP_MS,
                &mut result,
            );
            (result, answered)
        };
        if !answered {
            let _ = writeln!(
                self.err,
                "error: the active daemon did not answer the stop request; if it is stuck, terminate pid {} directly",
                status.daemon_pid
            );
            return 1;
        }
        if result.busy {
            let _ = writeln!(
                self.out,
                "daemon: NOT stopped — {} committed client(s) still use it.",
                result.committed_clients
            );
            print_clients(
                &mut self.out,
                &result.client_pids,
                result.client_count,
                result.committed_clients,
            );
            let _ = self.out.write_all(b"Close these sessions/commands first, then retry `daemon stop`.\n");
            return 1;
        }
        if !result.accepted {
            let _ = self.out.write_all(b"daemon: already stopping\n");
        } else {
            let _ = writeln!(
                self.out,
                "daemon: stopping (pid {})",
                status.daemon_pid
            );
        }
        0
    }

    fn finish_ui(
        &mut self,
        client: &mut Handle,
        port: c_int,
        browser: bool,
    ) -> c_int {
        // SAFETY: native UI completion may consume the live connection and
        // clear its slot. Otherwise close it once on return.
        unsafe {
            let result = super::readiness_native::finish_ui_open(
                client,
                port,
                browser,
                &mut self.out,
                &mut self.err,
            );
            if !client.is_null() {
                cbm_daemon_runtime_client_close(*client, CLOSE_MS);
                *client = ptr::null_mut();
            }
            result
        }
    }

    fn existing(
        &mut self,
        status: &Status,
        port: c_int,
        browser: bool,
    ) -> c_int {
        if status.permanent {
            let _ = writeln!(
                self.out,
                "daemon: already active (permanent, pid {})",
                status.daemon_pid
            );
        } else {
            let _ = writeln!(
                self.out,
                "daemon: already active (session-managed, pid {}) — it stops with its last session; run `daemon stop` first if you want a permanent one",
                status.daemon_pid
            );
        }
        if !ui_supported() {
            if port > 0 || browser {
                let _ = self.err.write_all(WITHOUT_UI);
            }
            return 0;
        }
        let config = ui_config();
        if !config.enabled {
            print_ui_config(&mut self.out);
            if browser {
                let _ = self.err.write_all(b"error: UI is disabled for the active daemon; browser was not opened\n");
            }
            return c_int::from(browser);
        }
        if port > 0 && port != config.port {
            let _ = writeln!(
                self.err,
                "warning: the active daemon remains configured on port {}; stop it before starting on --port={port}",
                config.port
            );
        }
        let mut client = ptr::null_mut();
        if browser {
            // SAFETY: native connect borrows the endpoint/identity and initializes the result.
            unsafe {
                let mut result = std::mem::zeroed();
                client = cbm_daemon_runtime_client_connect(
                    self.endpoint,
                    self.identity,
                    CONNECT_MS,
                    &mut result,
                );
            }
            if client.is_null() {
                let _ = self.err.write_all(b"error: the active daemon generation could not be authenticated; browser was not opened\n");
                return 1;
            }
        }
        self.finish_ui(&mut client, config.port, browser)
    }

    fn start(
        &mut self,
        executable: *const c_char,
        port: c_int,
        browser: bool,
    ) -> c_int {
        let config = BootstrapConfig {
            role: ProcessRole::McpClient,
            endpoint: self.endpoint,
            identity: self.identity,
            executable_path: executable,
            connect_timeout_ms: CONNECT_MS,
            startup_timeout_ms: START_MS,
            spawn_permanent: true,
        };
        // SAFETY: the config borrows native entry state and the bootstrap
        // initializes a native-layout result, transferring its client on success.
        let (mut result, status) = unsafe {
            let mut result = std::mem::zeroed();
            let status = cbm_entry_client_bootstrap_with_upgrade(
                &config,
                &mut result,
                true,
            );
            (result, status)
        };
        if status != 2 || result.client.is_null() {
            let message = c_bytes(&result.message);
            let _ = self.err.write_all(b"error: ");
            let _ = self.err.write_all(if message.is_empty() {
                b"the permanent daemon could not be started"
            } else {
                message
            });
            let _ = self.err.write_all(b"\n");
            if status == 3 {
                let _ = self.err.write_all(b"hint: a daemon of a different build is active; `mori daemon stop` retires it.\n");
            }
            return 1;
        }
        let mut ui_port = 0;
        let mut ui_configured = false;
        let config = ui_config();
        // SAFETY: the saved config and writable output remain live during the native decision.
        let ui_requested = unsafe {
            cbm_ui_config_daemon_start_ui(&config, port, browser, &mut ui_port)
        };
        if ui_supported() && ui_requested {
            // SAFETY: the client is live, the native context/config APIs are synchronous.
            ui_configured = unsafe {
                cbm_rust_set_client_context(
                    result.client,
                    c".".as_ptr(),
                    0,
                    ptr::null(),
                    ptr::null(),
                    START_MS,
                ) && !cbm_entry_daemon_ui_config_refused()
                    && cbm_daemon_application_client_set_ui_config(
                        result.client,
                        3,
                        true,
                        ui_port,
                        START_MS,
                    ) == 1
            };
            if !ui_configured {
                if port > 0 || browser {
                    let _ = self.err.write_all(b"error: the daemon did not accept the UI configuration; browser was not opened\n");
                    // SAFETY: the bootstrap transferred this client to the caller.
                    unsafe {
                        cbm_daemon_runtime_client_close(result.client, CLOSE_MS)
                    };
                    return 1;
                }
                let _ = self.err.write_all(b"warning: the daemon started but did not accept the UI configuration; the UI is unavailable until the next `daemon start`\n");
            }
        } else if port > 0 || browser {
            let _ = self.err.write_all(WITHOUT_UI);
        }
        let (started, active) = self.status();
        if active {
            let _ = writeln!(
                self.out,
                "daemon: started (permanent, pid {})",
                started.daemon_pid
            );
        } else {
            let _ = self.out.write_all(b"daemon: started (permanent)\n");
        }
        let _ = self.out.write_all(b"It survives idle periods and session ends; `mori daemon stop` retires it.\n");
        if ui_supported() && !ui_requested {
            print_ui_config(&mut self.out);
        }
        if ui_supported() && ui_configured {
            return self.finish_ui(&mut result.client, ui_port, browser);
        }
        // SAFETY: the bootstrap transferred this live client to the caller.
        unsafe { cbm_daemon_runtime_client_close(result.client, CLOSE_MS) };
        0
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_run_daemon_ctl(
    argc: c_int,
    argv: *const *mut c_char,
    endpoint: *const c_void,
    identity: *const c_void,
    executable: *const c_char,
    out: *mut libc::FILE,
    err: *mut libc::FILE,
) -> c_int {
    if argc < 1 || argv.is_null() || out.is_null() || err.is_null() {
        return 1;
    }
    let mut control = Control {
        endpoint,
        identity,
        out: Stream(out),
        err: Stream(err),
    };
    let mut command = None;
    let mut browser = false;
    let mut port = 0;
    // SAFETY: native entry supplies argc readable argv slots.
    let args = unsafe { std::slice::from_raw_parts(argv, argc as usize) };
    for &arg in args.iter().skip(1) {
        if arg.is_null() {
            return 1;
        }
        // SAFETY: every argument is a live NUL-terminated native string.
        let value = unsafe { CStr::from_ptr(arg) }.to_bytes();
        match value {
            b"daemon" => {}
            b"start" | b"stop" | b"status" => command = Some(value),
            b"--open" => browser = true,
            _ if value.starts_with(b"--port=") => {
                // SAFETY: the prefix establishes the offset within this C string.
                port = unsafe { libc::atoi(arg.add(7)) };
                if !(1..65536).contains(&port) {
                    let _ = control.err.write_all(
                        b"error: --port requires a value between 1 and 65535\n",
                    );
                    return 1;
                }
            }
            _ => {
                let _ = control.err.write_all(b"error: unknown daemon option: ");
                let _ = control.err.write_all(value);
                let _ = control.err.write_all(b"\n");
                command = None;
                break;
            }
        }
    }
    let Some(command) = command else {
        let _ = control.err.write_all(
            b"usage: mori daemon <start|stop|status> [--open] [--port=N]\n",
        );
        return 1;
    };
    let (status, active) = control.status();
    match command {
        b"status" => print_status(&mut control.out, &status, active),
        b"stop" => control.stop(&status, active),
        _ if active => control.existing(&status, port, browser),
        _ => control.start(executable, port, browser),
    }
}

#[repr(C)]
struct ActivationResult {
    accepted: bool,
    active_clients: u64,
    active_connections: u64,
}

unsafe extern "C" {
    fn cbm_daemon_bootstrap_execute(
        config: *const BootstrapConfig,
        result: *mut BootstrapResult,
    ) -> c_int;
    fn cbm_daemon_conflict_remedy_format(
        status: *const Status,
        out: *mut c_char,
        size: usize,
    ) -> bool;
    fn cbm_daemon_runtime_request_activation_shutdown(
        endpoint: *const c_void,
        identity: *const c_void,
        action: c_int,
        timeout: u32,
        result: *mut ActivationResult,
    ) -> bool;
    fn cbm_rust_startup_timeout_ms() -> u32;
    fn cbm_config_cli_output(error: bool, data: *const u8, len: usize) -> usize;
}

fn diagnostic(bytes: &[u8]) {
    crate::ffi_output::bytes(bytes);
    // SAFETY: the native stderr writer borrows this initialized byte slice.
    unsafe { cbm_config_cli_output(true, bytes.as_ptr(), bytes.len()) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_conflict_remedy_probe(
    endpoint: *const c_void,
    identity: *const c_void,
    known: *const Status,
    out: *mut c_char,
    size: usize,
) {
    if out.is_null() || size == 0 {
        return;
    }
    let mut active = known;
    // SAFETY: the native status probe initializes a local native-layout result.
    // The known-status pointer, when provided, is borrowed from the caller.
    unsafe {
        let mut probed = std::mem::zeroed();
        if active.is_null()
            && !endpoint.is_null()
            && !identity.is_null()
            && cbm_daemon_runtime_request_status(
                endpoint,
                identity,
                PROBE_MS,
                &mut probed,
            )
        {
            active = &probed;
        }
        if !cbm_daemon_conflict_remedy_format(active, out, size) {
            crate::ffi_output::write(out, 0);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_entry_client_bootstrap_with_upgrade(
    config: *const BootstrapConfig,
    result: *mut BootstrapResult,
    report_lifecycle: bool,
) -> c_int {
    if config.is_null() || result.is_null() {
        return 0;
    }
    // SAFETY: the native caller supplies these live records; bootstrap initializes result.
    let mut status = unsafe { cbm_daemon_bootstrap_execute(config, result) };
    if status != 3 {
        return status;
    }
    // SAFETY: the checked config pointer is live and contains the C entry's identity.
    let config_ref = unsafe { &*config };
    let Some(identity) =
        (unsafe { config_ref.identity.cast::<BuildIdentity>().as_ref() })
    else {
        return status;
    };
    // SAFETY: the identity's version points at the process's static C version string.
    let version =
        unsafe { CStr::from_ptr(identity.semantic_version) }.to_bytes();
    // SAFETY: the status probe initializes the local record.
    let (active, known) = unsafe {
        let mut active = std::mem::zeroed();
        let known = cbm_daemon_runtime_request_status(
            config_ref.endpoint,
            config_ref.identity,
            CONNECT_MS,
            &mut active,
        );
        (active, known)
    };
    // SAFETY: bootstrap initialized the result; its remedy buffer is writable.
    let remedy = unsafe { &mut (*result).remedy };
    if !known
        || !active.permanent
        || !super::options::semver_newer(version, c_bytes(&active.version))
    {
        // SAFETY: all pointers remain live during the probe.
        unsafe {
            cbm_rust_conflict_remedy_probe(
                config_ref.endpoint,
                config_ref.identity,
                if known { &active } else { ptr::null() },
                remedy.as_mut_ptr().cast(),
                remedy.len(),
            )
        };
        return status;
    }
    if report_lifecycle {
        diagnostic(b"mori: retiring the active permanent daemon (");
        diagnostic(c_bytes(&active.version));
        diagnostic(
            format!(", pid {}) for this newer build (", active.daemon_pid)
                .as_bytes(),
        );
        diagnostic(version);
        diagnostic(b")\n");
    }
    // SAFETY: the authenticated update-drain request borrows the current native identity.
    let accepted = unsafe {
        let mut drain: ActivationResult = std::mem::zeroed();
        cbm_daemon_runtime_request_activation_shutdown(
            config_ref.endpoint,
            config_ref.identity,
            2,
            cbm_rust_startup_timeout_ms(),
            &mut drain,
        ) && drain.accepted
    };
    if !accepted {
        diagnostic(b"mori: the active daemon did not accept the upgrade drain; run `mori daemon stop`\n");
        // SAFETY: the known active status and result buffer remain live.
        unsafe {
            cbm_rust_conflict_remedy_probe(
                config_ref.endpoint,
                config_ref.identity,
                &active,
                remedy.as_mut_ptr().cast(),
                remedy.len(),
            )
        };
        return status;
    }
    // SAFETY: the native bootstrap reinitializes the result for the single retry.
    status = unsafe { cbm_daemon_bootstrap_execute(config, result) };
    if status == 3 {
        // SAFETY: result is initialized again and the remedy buffer is writable.
        let remedy = unsafe { &mut (*result).remedy };
        unsafe {
            cbm_rust_conflict_remedy_probe(
                config_ref.endpoint,
                config_ref.identity,
                ptr::null(),
                remedy.as_mut_ptr().cast(),
                remedy.len(),
            )
        };
    }
    status
}

unsafe extern "C" {
    fn cbm_entry_daemon_endpoint_new() -> Handle;
    fn cbm_entry_daemon_endpoint_free(endpoint: Handle);
    fn cbm_http_server_resolve_binary_path(
        argv0: *const c_char,
        out: *mut c_char,
        size: usize,
    ) -> bool;
    fn cbm_entry_build_identity(identity: *mut BuildIdentity) -> c_int;
    fn cbm_log_get_level() -> c_int;
    fn cbm_rust_session_context(
        preferred: *const c_char,
        root: *mut c_char,
        allowed: *mut c_char,
        allowed_ptr: *mut *const c_char,
    ) -> bool;
    fn cbm_daemon_application_client_tool(
        client: Handle,
        tool: *const c_char,
        args: *const c_char,
        response: *mut *mut u8,
        length: *mut u32,
        timeout: u32,
    ) -> c_int;
    fn cbm_entry_alloc(size: usize) -> *mut c_void;
    fn cbm_entry_free(memory: *mut c_void);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_local_cli_daemon_execute(
    tool_name: *const c_char,
    args_json: *const c_char,
    quiet: bool,
) -> *mut c_char {
    // SAFETY: endpoint creation and executable/identity resolution return
    // native-owned resources. The local buffers are live through bootstrap.
    let (endpoint, executable, identity, prepared) = unsafe {
        let endpoint = cbm_entry_daemon_endpoint_new();
        let mut executable = [0u8; 4096];
        let mut identity: BuildIdentity = std::mem::zeroed();
        let prepared = !endpoint.is_null()
            && cbm_http_server_resolve_binary_path(
                ptr::null(),
                executable.as_mut_ptr().cast(),
                executable.len(),
            )
            && cbm_entry_build_identity(&mut identity) == 0;
        (endpoint, executable, identity, prepared)
    };
    if !prepared {
        diagnostic(
            b"error: daemon-backed CLI coordination could not be prepared\n",
        );
        // SAFETY: the endpoint creator transfers ownership or NULL.
        unsafe { cbm_entry_daemon_endpoint_free(endpoint) };
        return ptr::null_mut();
    }
    // SAFETY: configuration borrows the live native identity and executable path.
    let (bootstrap, status) = unsafe {
        let config = BootstrapConfig {
            role: ProcessRole::McpClient,
            endpoint,
            identity: (&identity as *const BuildIdentity).cast(),
            executable_path: executable.as_ptr().cast(),
            connect_timeout_ms: CONNECT_MS,
            startup_timeout_ms: cbm_rust_startup_timeout_ms(),
            spawn_permanent: false,
        };
        let mut bootstrap = std::mem::zeroed();
        let status = cbm_entry_client_bootstrap_with_upgrade(
            &config,
            &mut bootstrap,
            !quiet,
        );
        cbm_entry_daemon_endpoint_free(endpoint);
        (bootstrap, status)
    };
    if status != 2 || bootstrap.client.is_null() {
        let message = c_bytes(&bootstrap.message);
        diagnostic(b"error: ");
        diagnostic(if message.is_empty() {
            b"no CBM daemon connection for CLI execution"
        } else {
            message
        });
        diagnostic(b"\n");
        let remedy = c_bytes(&bootstrap.remedy);
        if !remedy.is_empty() {
            diagnostic(b"hint: ");
            diagnostic(remedy);
            diagnostic(b"\n");
        }
        return ptr::null_mut();
    }
    // SAFETY: native log level is initialized before CLI dispatch.
    if bootstrap.daemon_spawned && unsafe { cbm_log_get_level() } <= 1 {
        diagnostic(b"hint: this command started a temporary CBM daemon. `mori daemon start` keeps one warm and removes this startup cost from every CLI command.\n");
    }
    let mut root = [0u8; 4096];
    let mut allowed = [0u8; 4096];
    let mut allowed_ptr = ptr::null();
    let mut response = ptr::null_mut();
    let mut length = 0;
    let mut result: *mut c_char = ptr::null_mut();
    // SAFETY: the connection, original arguments, and writable native-layout
    // output buffers are live. C owns the response and copies it for its CLI caller.
    unsafe {
        let context_ok = cbm_rust_session_context(
            ptr::null(),
            root.as_mut_ptr().cast(),
            allowed.as_mut_ptr().cast(),
            &mut allowed_ptr,
        ) && cbm_rust_set_client_context(
            bootstrap.client,
            root.as_ptr().cast(),
            0,
            ptr::null(),
            ptr::null(),
            CONNECT_MS,
        );
        if context_ok
            && cbm_daemon_application_client_tool(
                bootstrap.client,
                tool_name,
                args_json,
                &mut response,
                &mut length,
                24 * 60 * 60 * 1000,
            ) == 1
            && !response.is_null()
            && length > 0
            && let Some(size) = (length as usize).checked_add(1)
        {
            result = cbm_entry_alloc(size).cast();
            if !result.is_null() {
                ptr::copy_nonoverlapping(
                    response,
                    result.cast(),
                    length as usize,
                );
                result.add(length as usize).write(0);
                crate::ffi_output::written(result, size);
            }
        }
        cbm_entry_free(response.cast());
        if result.is_null() {
            diagnostic(b"error: daemon-backed CLI execution failed\n");
        }
        cbm_daemon_runtime_client_close(bootstrap.client, CLOSE_MS);
    }
    result
}
