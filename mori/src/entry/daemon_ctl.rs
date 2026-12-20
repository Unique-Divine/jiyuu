//! Native daemon control commands and their terminal output.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::Write;
use std::ptr;

use super::ffi::{Stream, c_bytes};
use crate::startup::ProcessRole;

type Handle = *mut c_void;
const PROBE_MS: u32 = 3000;
const START_MS: u32 = 30000;
const STOP_MS: u32 = 10000;
const CONNECT_MS: u32 = 1000;
const CLOSE_MS: u32 = 5000;
const WITHOUT_UI: &[u8] = b"warning: this binary was built without UI support; --port/--open have no effect\n";

#[repr(C)]
struct Status {
    permanent: bool,
    stopping: bool,
    committed_clients: u16,
    daemon_pid: u32,
    client_count: u8,
    client_pids: [u32; 8],
    fingerprint: [u8; 65],
    version: [u8; 12],
    muted_endpoint_holder_pid: u64,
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
struct Conflict {
    status: c_int,
    active_version: [u8; 64],
    active_build: [u8; 65],
    requested_version: [u8; 64],
    requested_build: [u8; 65],
    active_cache: [u8; 65],
    requested_cache: [u8; 65],
}

#[repr(C)]
struct ConnectResult {
    status: c_int,
    hello_status: c_int,
    client_id: u64,
    authenticated_process_id: u64,
    muted_endpoint_holder_pid: u64,
    conflict: Conflict,
    message: [u8; 512],
}

#[repr(C)]
struct BootstrapConfig {
    role: ProcessRole,
    endpoint: *const c_void,
    identity: *const c_void,
    executable_path: *const c_char,
    connect_timeout_ms: u32,
    startup_timeout_ms: u32,
    spawn_permanent: bool,
}

#[repr(C)]
struct BootstrapResult {
    status: c_int,
    client: Handle,
    connect_result: ConnectResult,
    daemon_spawned: bool,
    message: [u8; 512],
    remedy: [u8; 640],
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
    fn cbm_entry_client_bootstrap_with_upgrade(
        config: *const BootstrapConfig,
        result: *mut BootstrapResult,
        report_lifecycle: bool,
    ) -> c_int;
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
    fn cbm_entry_daemon_ctl_apply_ui_config(
        client: Handle,
        mask: u8,
        port: c_int,
        timeout: u32,
    ) -> bool;
    fn cbm_entry_daemon_ctl_finish_ui_open(
        client: *mut Handle,
        port: c_int,
        browser: bool,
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
            let result =
                cbm_entry_daemon_ctl_finish_ui_open(client, port, browser);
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
                ) && cbm_entry_daemon_ctl_apply_ui_config(
                    result.client,
                    3,
                    ui_port,
                    START_MS,
                )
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
