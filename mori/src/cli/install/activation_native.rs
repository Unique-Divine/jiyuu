//! Adapter to the daemon coordination APIs retained in C.

#[cfg(not(test))]
use super::guard_scoped;
use super::{
    Coordination, DaemonResult, Diagnostic, LogRecord, Scope, deadline_after,
    remaining_timeout,
};
use crate::daemon_service::PROTOCOL_VERSION;
use libc::{FILE, c_char, c_int, c_void};
use sha2::{Digest, Sha256};
use std::ffi::{CStr, CString};
use std::io::Write;
use std::ptr::{null, null_mut};
use std::time::Duration;

type Handle = *mut c_void;
const CONTROL_MS: u32 = 2000;
const DRAIN_MS: u32 = 15000;
/// `CBM_DAEMON_HELLO_CACHE_CONFLICT`.
const CACHE_CONFLICT: c_int = 7;

#[repr(C)]
struct Identity {
    version: *const c_char,
    build: *const c_char,
    cache: *const c_char,
    protocol: u32,
}

#[repr(C)]
struct Conflict {
    status: c_int,
    active_version: [c_char; 64],
    active_build: [c_char; 65],
    requested_version: [c_char; 64],
    requested_build: [c_char; 65],
    active_cache: [c_char; 65],
    requested_cache: [c_char; 65],
    active_protocol: u32,
    requested_protocol: u32,
}

#[repr(C)]
struct Connect {
    status: c_int,
    hello_status: c_int,
    client_id: u64,
    process_id: u64,
    muted_pid: u64,
    conflict: Conflict,
    message: [c_char; 512],
}

#[repr(C)]
#[derive(Default)]
struct Shutdown {
    accepted: bool,
    clients: u64,
    connections: u64,
}

// Other modules declare some of these with their own names for the same
// C types (runtime.h, ipc.h).
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_now_ms() -> u64;
    fn cbm_safe_getenv(
        name: *const c_char,
        buf: *mut c_char,
        size: usize,
        fallback: *const c_char,
    ) -> *const c_char;
    fn cbm_resolve_cache_dir() -> *const c_char;
    fn cbm_canonical_path(
        path: *const c_char,
        buf: *mut c_char,
        size: usize,
    ) -> c_int;
    fn cbm_mkdir_p_ex(path: *const c_char, mode: c_int, policy: u32) -> bool;
    fn cbm_is_dir(path: *const c_char) -> bool;
    fn cbm_daemon_ipc_private_directory_secure(path: *const c_char) -> bool;
    fn cbm_normalize_path_sep(path: *mut c_char) -> *mut c_char;
    fn cbm_daemon_bootstrap_endpoint_new(parent: *const c_char) -> Handle;
    fn cbm_daemon_ipc_endpoint_free(endpoint: Handle);
    fn cbm_daemon_ipc_endpoint_runtime_dir(endpoint: Handle) -> *const c_char;
    fn cbm_daemon_ipc_startup_lock_try_acquire(
        endpoint: Handle,
        lock: *mut Handle,
    ) -> c_int;
    fn cbm_daemon_ipc_startup_lock_release(lock: *mut Handle) -> bool;
    fn cbm_daemon_ipc_generation_probe_under_startup_lock(
        endpoint: Handle,
        lock: Handle,
    ) -> c_int;
    fn cbm_daemon_runtime_request_activation_shutdown(
        endpoint: Handle,
        identity: *const Identity,
        action: c_int,
        timeout: u32,
        result: *mut Shutdown,
    ) -> bool;
    fn cbm_daemon_ipc_lifetime_reservation_probe(endpoint: Handle) -> c_int;
    fn cbm_daemon_runtime_client_connect(
        endpoint: Handle,
        identity: *const Identity,
        timeout: u32,
        result: *mut Connect,
    ) -> Handle;
    fn cbm_daemon_runtime_client_close(client: Handle, timeout: u32) -> bool;
    fn cbm_index_supervisor_build_fingerprint() -> *const c_char;
    fn cbm_daemon_runtime_process_build_fingerprint(
        pid: u64,
        out: *mut c_char,
    ) -> bool;
    fn cbm_daemon_ipc_private_log_open(
        dir: *const c_char,
        name: *const c_char,
        cap: usize,
    ) -> *mut FILE;
    fn cbm_daemon_ipc_validation_detail() -> *const c_char;
    fn cbm_log(level: c_int, message: *const c_char, ...);
    #[cfg(windows)]
    fn _commit(fd: c_int) -> c_int;
    #[cfg(windows)]
    fn _wputenv_s(name: *const u16, value: *const u16) -> c_int;
}

fn now() -> u64 {
    // SAFETY: the C monotonic clock takes no inputs.
    unsafe { cbm_now_ms() }
}

fn pause() {
    std::thread::sleep(Duration::from_millis(10));
}

fn owned_text(pointer: *const c_char) -> String {
    if pointer.is_null() {
        return String::new();
    }
    // SAFETY: callers supply a live, NUL-terminated C API string.
    unsafe { CStr::from_ptr(pointer) }
        .to_string_lossy()
        .into_owned()
}

fn set_cache(value: Option<&CStr>) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: the CLI runs activation before spawning concurrent operations; the C strings are NUL terminated.
        unsafe {
            match value {
                Some(value) => {
                    libc::setenv(c"CBM_CACHE_DIR".as_ptr(), value.as_ptr(), 1)
                        == 0
                }
                None => libc::unsetenv(c"CBM_CACHE_DIR".as_ptr()) == 0,
            }
        }
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetLastError() -> u32;
            fn SetLastError(error: u32);
            fn SetEnvironmentVariableW(
                name: *const u16,
                value: *const u16,
            ) -> i32;
        }
        let name: Vec<u16> = "CBM_CACHE_DIR".encode_utf16().chain([0]).collect();
        let text = match value {
            Some(value) => match value.to_str() {
                Ok(text) => text,
                Err(_) => return false,
            },
            None => "",
        };
        let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
        // SAFETY: both buffers are NUL terminated and live; NULL deletes the Win32 variable.
        unsafe {
            if _wputenv_s(name.as_ptr(), wide.as_ptr()) != 0 {
                return false;
            }
            SetLastError(0);
            let updated = SetEnvironmentVariableW(
                name.as_ptr(),
                if value.is_some() {
                    wide.as_ptr()
                } else {
                    null()
                },
            );
            updated != 0 || (value.is_none() && GetLastError() == 203)
        }
    }
}

struct Backend<'a> {
    action: c_int,
    version: &'a CStr,
    target_version: &'a str,
    target_build: &'a str,
    required: bool,
    original_cache: Option<CString>,
    overridden: bool,
    build: CString,
    cache: CString,
    endpoint: Handle,
    startup: Handle,
    log: *mut FILE,
    deadline: u64,
    result: DaemonResult,
    shutdown: bool,
    cleanup_ok: bool,
    detail: String,
    active_cache: String,
}

impl<'a> Backend<'a> {
    fn new(
        action: c_int,
        version: &'a CStr,
        target: (&'a str, &'a str),
        required: bool,
    ) -> Self {
        Self {
            action,
            version,
            target_version: target.0,
            target_build: target.1,
            required,
            original_cache: None,
            overridden: false,
            build: CString::default(),
            cache: CString::default(),
            endpoint: null_mut(),
            startup: null_mut(),
            log: null_mut(),
            deadline: deadline_after(now(), DRAIN_MS),
            result: DaemonResult::default(),
            shutdown: false,
            cleanup_ok: true,
            detail: String::new(),
            active_cache: String::new(),
        }
    }

    fn identity(&self) -> Identity {
        Identity {
            version: self.version.as_ptr(),
            build: self.build.as_ptr(),
            cache: self.cache.as_ptr(),
            protocol: PROTOCOL_VERSION,
        }
    }

    fn action_text(&self) -> &'static str {
        match self.action {
            1 => "install",
            2 => "update",
            3 => "uninstall",
            _ => "activation",
        }
    }

    fn init(&mut self, runtime_parent: Option<&CStr>) -> bool {
        let mut original = [0; 4096];
        let mut canonical = [0; 4096];
        let mut build = [0; 65];
        // SAFETY: local buffers match the declared capacities; returned C strings are copied before further calls.
        unsafe {
            let ptr = cbm_safe_getenv(
                c"CBM_CACHE_DIR".as_ptr(),
                original.as_mut_ptr(),
                original.len(),
                null(),
            );
            self.original_cache =
                (!ptr.is_null()).then(|| CStr::from_ptr(ptr).to_owned());
            let requested = cbm_resolve_cache_dir();
            if requested.is_null() || *requested == 0 {
                return false;
            }
            if cbm_canonical_path(
                requested,
                canonical.as_mut_ptr(),
                canonical.len(),
            ) == 0
                && (!cbm_mkdir_p_ex(requested, 0o700, 1)
                    || cbm_canonical_path(
                        requested,
                        canonical.as_mut_ptr(),
                        canonical.len(),
                    ) == 0)
            {
                return false;
            }
            if !cbm_is_dir(canonical.as_ptr())
                || !cbm_daemon_ipc_private_directory_secure(canonical.as_ptr())
            {
                return false;
            }
            cbm_normalize_path_sep(canonical.as_mut_ptr());
            let canonical = CStr::from_ptr(canonical.as_ptr());
            if !set_cache(Some(canonical)) {
                return false;
            }
            self.overridden = true;
            self.cache = CString::new(format!(
                "{:x}",
                Sha256::digest(canonical.to_bytes())
            ))
            .unwrap_or_default();
            self.endpoint = cbm_daemon_bootstrap_endpoint_new(
                runtime_parent.map_or(null(), CStr::as_ptr),
            );
            if self.endpoint.is_null() {
                return false;
            }
            let captured = cbm_index_supervisor_build_fingerprint();
            if !captured.is_null() && *captured != 0 {
                let bytes = CStr::from_ptr(captured).to_bytes();
                self.build = CString::new(&bytes[..bytes.len().min(64)])
                    .unwrap_or_default();
            } else if cbm_daemon_runtime_process_build_fingerprint(
                u64::from(std::process::id()),
                build.as_mut_ptr(),
            ) {
                self.build = CStr::from_ptr(build.as_ptr()).to_owned();
            } else {
                return false;
            }
            let mut dir = canonical.to_bytes().to_vec();
            dir.extend_from_slice(b"/logs");
            let Ok(dir) = CString::new(dir) else {
                return false;
            };
            self.log = cbm_daemon_ipc_private_log_open(
                dir.as_ptr(),
                c"activation-events.ndjson".as_ptr(),
                1024 * 1024,
            );
            !self.log.is_null()
        }
    }

    fn guard_decision(&self, decision: &str) {
        let clients = CString::new(self.result.active_clients.to_string())
            .unwrap_or_default();
        let decision = CString::new(decision).unwrap_or_default();
        let active =
            CString::new(self.active_cache.as_str()).unwrap_or_default();
        // SAFETY: the endpoint is live and all variadic arguments are NUL-terminated strings with a NULL sentinel.
        unsafe {
            cbm_log(
                1,
                c"activation.guard".as_ptr(),
                c"scope".as_ptr(),
                cbm_daemon_ipc_endpoint_runtime_dir(self.endpoint),
                c"cache".as_ptr(),
                self.cache.as_ptr(),
                c"clients".as_ptr(),
                clients.as_ptr(),
                c"decision".as_ptr(),
                decision.as_ptr(),
                c"active_cache".as_ptr(),
                active.as_ptr(),
                null::<c_char>(),
            );
        }
    }
}

impl Coordination for Backend<'_> {
    fn resolve_scope(&mut self) -> Scope {
        if !self.required {
            return Scope::NothingToReplace;
        }
        // SAFETY: the endpoint and identity are live, and zero is valid for
        // every field of the result.
        let conflict = unsafe {
            if cbm_daemon_ipc_lifetime_reservation_probe(self.endpoint) == 0 {
                return Scope::Active;
            }
            let mut result: Connect = std::mem::zeroed();
            let client = cbm_daemon_runtime_client_connect(
                self.endpoint,
                &self.identity(),
                CONTROL_MS,
                &mut result,
            );
            if !client.is_null() {
                cbm_daemon_runtime_client_close(client, CONTROL_MS);
            }
            (result.hello_status == CACHE_CONFLICT).then_some(result.conflict)
        };
        // A daemon that does not name its cache is older than this command.
        // Leaving it up would strand it on the binary it was started from.
        let Some(conflict) = conflict else {
            return Scope::Active;
        };
        self.active_cache = owned_text(conflict.active_cache.as_ptr());
        Scope::Foreign
    }

    fn report_scope(&mut self, scope: &Scope) {
        // SAFETY: endpoint remains valid throughout the guard.
        let runtime = owned_text(unsafe {
            cbm_daemon_ipc_endpoint_runtime_dir(self.endpoint)
        });
        let action = self.action_text();
        match scope {
            Scope::NothingToReplace => {
                self.detail = format!(
                    "nothing to quiesce: published binary and indexes unchanged; scope={runtime}"
                );
                self.guard_decision("nothing_to_replace");
                println!(
                    "No CBM session needs to stop for {action}: the published binary and indexes are unchanged."
                );
            }
            Scope::Foreign => {
                let active: String =
                    self.active_cache.chars().take(12).collect();
                let cache: String =
                    self.cache.to_string_lossy().chars().take(12).collect();
                self.detail = format!(
                    "active daemon serves another cache namespace ({active}), this {action} targets {cache}; scope={runtime}; nothing stopped"
                );
                self.guard_decision("foreign_daemon");
                println!(
                    "Leaving the running CBM daemon and its sessions untouched: it serves another CBM_CACHE_DIR than this {action} targets. It keeps running its current binary until `mori daemon stop`."
                );
            }
            Scope::Active => return,
        }
        let _ = std::io::stdout().flush();
    }

    fn scope_detail(&self) -> String {
        self.detail.clone()
    }

    fn log(&mut self, phase: &str, detail: &str) -> bool {
        if self.log.is_null() {
            return false;
        }
        let record = LogRecord {
            event: "cbm.activation",
            phase,
            action: self.action_text(),
            requester_pid: i64::from(std::process::id()),
            timestamp_unix_s: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |v| v.as_secs() as i64),
            source_version: &self.version.to_string_lossy(),
            source_build: &self.build.to_string_lossy(),
            daemon_active_clients: self.result.active_clients as i64,
            daemon_active_connections: self.result.active_connections as i64,
            restart_required: true,
            target_version: self.target_version,
            target_build: self.target_build,
            detail,
        };
        let Ok(mut line) = serde_json::to_vec(&record) else {
            return false;
        };
        line.push(b'\n');
        // SAFETY: the file is owned by this context and the byte buffer is live.
        unsafe {
            if libc::fwrite(line.as_ptr().cast(), 1, line.len(), self.log)
                != line.len()
                || libc::fflush(self.log) != 0
            {
                return false;
            }
            #[cfg(unix)]
            {
                let fd = libc::fileno(self.log);
                fd >= 0 && libc::fsync(fd) == 0
            }
            #[cfg(windows)]
            {
                let fd = libc::fileno(self.log);
                fd >= 0 && _commit(fd) == 0
            }
        }
    }

    fn stop_message(&mut self) {
        println!(
            "Stopping active CBM sessions and operations for {}...",
            self.action_text()
        );
        let _ = std::io::stdout().flush();
    }

    fn acquire_startup(&mut self) -> i32 {
        loop {
            // SAFETY: live endpoint, writable lock output.
            let status = unsafe {
                cbm_daemon_ipc_startup_lock_try_acquire(
                    self.endpoint,
                    &mut self.startup,
                )
            };
            if status != 0 {
                return if self.startup.is_null() { -1 } else { status };
            }
            if !self.retry() {
                return 0;
            }
        }
    }

    fn request_shutdown(&mut self) {
        let mut result = Shutdown::default();
        // SAFETY: endpoint and identity are live; result is writable for the call.
        if unsafe {
            cbm_daemon_runtime_request_activation_shutdown(
                self.endpoint,
                &self.identity(),
                self.action,
                remaining_timeout(now(), self.deadline).min(CONTROL_MS),
                &mut result,
            )
        } {
            self.result.merge(&DaemonResult {
                accepted: result.accepted,
                active_clients: result.clients,
                active_connections: result.connections,
            });
        }
        self.shutdown = true;
    }

    fn retry(&mut self) -> bool {
        pause();
        now() < self.deadline
    }

    fn release_startup(&mut self) {
        let deadline = deadline_after(now(), CONTROL_MS);
        while !self.startup.is_null() {
            // SAFETY: the startup claim belongs to this context.
            unsafe {
                cbm_daemon_ipc_startup_lock_release(&mut self.startup);
            }
            if self.startup.is_null() {
                return;
            }
            if now() >= deadline {
                self.log("failed", "coordination cleanup timed out; process exit releases retained claims");
                // SAFETY: logger accepts NUL-terminated key/value strings and NULL sentinel.
                unsafe {
                    cbm_log(
                        3,
                        c"coordination.cleanup_timeout".as_ptr(),
                        c"component".as_ptr(),
                        c"startup_lock_cleanup".as_ptr(),
                        c"action".as_ptr(),
                        c"process_exit".as_ptr(),
                        null::<c_char>(),
                    );
                    libc::fflush(null_mut());
                    libc::_exit(1);
                }
            }
            pause();
        }
    }

    fn probe_generation(&mut self) -> i32 {
        // SAFETY: startup lock and endpoint are held by the context.
        let generation = unsafe {
            cbm_daemon_ipc_generation_probe_under_startup_lock(
                self.endpoint,
                self.startup,
            )
        };
        if generation == 0 {
            self.active_cache.clear();
            self.guard_decision(if self.shutdown {
                "daemon_drained"
            } else {
                "no_active_daemon"
            });
        }
        generation
    }

    fn shutdown_requested(&self) -> bool {
        self.shutdown
    }

    fn diagnostic(&mut self, diagnostic: Diagnostic) {
        visible_diagnostic(diagnostic);
    }

    fn close(&mut self) -> bool {
        self.release_startup();
        // SAFETY: each non-null handle is owned by this context and closed once.
        unsafe {
            if !self.log.is_null() {
                self.cleanup_ok &= libc::fclose(self.log) == 0;
                self.log = null_mut();
            }
            if !self.endpoint.is_null() {
                cbm_daemon_ipc_endpoint_free(self.endpoint);
                self.endpoint = null_mut();
            }
        }
        if self.overridden {
            self.cleanup_ok &= set_cache(self.original_cache.as_deref());
            self.overridden = false;
        }
        self.cleanup_ok
    }
}

fn visible_diagnostic(diagnostic: Diagnostic) {
    let note = crate::activation_transaction::refusal_note();
    // SAFETY: the getter returns NULL or a NUL-terminated diagnostic string.
    let detail = owned_text(unsafe { cbm_daemon_ipc_validation_detail() });
    eprintln!("{}", diagnostic.message(&note, &detail));
}

#[cfg(not(test))]
pub(in crate::install) fn activate(
    action: c_int,
    version: &CStr,
    target: (&str, &str),
    required: bool,
    runtime_parent: Option<&CStr>,
    mutate: impl FnOnce() -> i32,
) -> i32 {
    let mut backend = Backend::new(action, version, target, required);
    if !backend.init(runtime_parent) {
        backend.close();
        visible_diagnostic(Diagnostic::Refused);
        return 1;
    }
    guard_scoped(backend, mutate)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With another number, the daemon would refuse the guard's probe, and
    /// the guard would stop a daemon that serves another cache.
    #[test]
    fn guard_probes_with_the_protocol_version() {
        let backend = Backend::new(3, c"1.0.0", ("", ""), true);
        assert_eq!(backend.identity().protocol, PROTOCOL_VERSION);
    }
}
