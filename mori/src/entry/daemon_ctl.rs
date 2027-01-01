//! Native daemon control commands and their terminal output.

use std::ffi::{c_char, c_int, c_void};
use std::io::Write;
use std::ptr;
use std::time::{Duration, Instant};

use super::ffi::{Stream, c_bytes};
use super::identity::BuildIdentity;
use crate::startup::ProcessRole;
use crate::ui_config;

type Handle = *mut c_void;
/// `CBM_DAEMON_HELLO_CACHE_CONFLICT`. Another daemon would not help.
pub(super) const CACHE_CONFLICT: c_int = 7;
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
    active_protocol: u32,
    requested_protocol: u32,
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

fn print_ui_config(out: &mut Stream) {
    if !ui_supported() {
        return;
    }
    let config = ui_config::load();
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
        let config = ui_config::load();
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
            let status = client_bootstrap(&config, &mut result);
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
            return 1;
        }
        let mut ui_configured = false;
        let config = ui_config::load();
        let ui_start = ui_config::daemon_start_port(&config, port, browser);
        let ui_requested = ui_start.is_some();
        let ui_port = ui_start.unwrap_or(0);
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
    endpoint: *const c_void,
    identity: *const c_void,
    executable: *const c_char,
    out: *mut libc::FILE,
    err: *mut libc::FILE,
) -> c_int {
    use crate::args::{DaemonAction, Parsed};

    let Some(&Parsed::Daemon { action, open, port }) =
        super::process::current().map(|invocation| &invocation.command)
    else {
        return 1;
    };
    if out.is_null() || err.is_null() {
        return 1;
    }
    let mut control = Control {
        endpoint,
        identity,
        out: Stream(out),
        err: Stream(err),
    };
    let port = c_int::from(port.unwrap_or(0));
    let (status, active) = control.status();
    match action {
        DaemonAction::Status => print_status(&mut control.out, &status, active),
        DaemonAction::Stop => control.stop(&status, active),
        DaemonAction::Start if active => control.existing(&status, port, open),
        DaemonAction::Start => control.start(executable, port, open),
    }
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
    fn cbm_rust_startup_timeout_ms() -> u32;
}

fn diagnostic(bytes: &[u8]) {
    crate::ffi_output::bytes(bytes);
    crate::config_cli::c_stdio_write(true, bytes);
}

/// Connect to the daemon, starting one when there is none. A conflict comes
/// back with a remedy that describes the running daemon, which stays up: other
/// sessions may be using it.
///
/// # Safety
/// The config and everything it points to must be live.
pub(super) unsafe fn client_bootstrap(
    config: &BootstrapConfig,
    result: &mut BootstrapResult,
) -> c_int {
    // SAFETY: the caller lends the config; bootstrap initializes the result.
    let status = unsafe { cbm_daemon_bootstrap_execute(config, result) };
    if status != 3 || result.connect_result.hello_status == CACHE_CONFLICT {
        return status;
    }
    // SAFETY: the status probe borrows the config's endpoint and identity and
    // initializes the local record, and the remedy buffer is writable.
    unsafe {
        let mut active = std::mem::zeroed();
        let known = cbm_daemon_runtime_request_status(
            config.endpoint,
            config.identity,
            PROBE_MS,
            &mut active,
        );
        if !cbm_daemon_conflict_remedy_format(
            if known { &active } else { ptr::null() },
            result.remedy.as_mut_ptr().cast(),
            result.remedy.len(),
        ) {
            result.remedy[0] = 0;
        }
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

/// What is left of the startup limit, but enough for a daemon that is not slow.
fn rest_of_startup(limit_ms: u32, spent: Duration) -> u32 {
    let spent = u32::try_from(spent.as_millis()).unwrap_or(u32::MAX);
    limit_ms.saturating_sub(spent).max(CONNECT_MS)
}

pub(crate) unsafe fn local_cli_daemon_execute(
    tool_name: *const c_char,
    args_json: *const c_char,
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
    // SAFETY: the settings are initialized before CLI dispatch.
    let startup_timeout_ms = unsafe { cbm_rust_startup_timeout_ms() };
    let started = Instant::now();
    // SAFETY: configuration borrows the live native identity and executable path.
    let (bootstrap, status) = unsafe {
        let config = BootstrapConfig {
            role: ProcessRole::McpClient,
            endpoint,
            identity: (&identity as *const BuildIdentity).cast(),
            executable_path: executable.as_ptr().cast(),
            connect_timeout_ms: CONNECT_MS,
            startup_timeout_ms,
            spawn_permanent: false,
        };
        let mut bootstrap = std::mem::zeroed();
        let status = client_bootstrap(&config, &mut bootstrap);
        cbm_entry_daemon_endpoint_free(endpoint);
        (bootstrap, status)
    };
    if status != 2 || bootstrap.client.is_null() {
        // Bootstrap has already printed the message of a failure it explains.
        if bootstrap.message[0] == 0 {
            diagnostic(b"error: no CBM daemon connection for CLI execution\n");
        }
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
            // As for the first answer: hanging up on a slow daemon ends it.
            rest_of_startup(startup_timeout_ms, started.elapsed()),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_waits_share_the_startup_limit() {
        for (limit, spent, rest) in [
            (6000, 0, 6000),
            (6000, 4000, 2000),
            (6000, 5001, 1000),
            (6000, 60_000, 1000),
            (0, 0, 1000),
        ] {
            let spent = Duration::from_millis(spent);
            assert_eq!(rest_of_startup(limit, spent), rest, "{spent:?}");
        }
    }
}
