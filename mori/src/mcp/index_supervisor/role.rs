//! Process role, recovery settings, and the executable identity used at exec.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static HOST: AtomicBool = AtomicBool::new(false);
static LOGGED: AtomicBool = AtomicBool::new(false);
static BUDGET: AtomicUsize = AtomicUsize::new(0);

#[derive(Default)]
struct Role {
    response: CString,
    fence: CString,
    claimed: bool,
    build: CString,
    attempted: bool,
}
static ROLE: std::sync::LazyLock<Mutex<Role>> =
    std::sync::LazyLock::new(|| Mutex::new(Role::default()));
fn role() -> std::sync::MutexGuard<'static, Role> {
    ROLE.lock().unwrap_or_else(|e| e.into_inner())
}

unsafe extern "C" {
    fn cbm_log_set_crash_durable(on: bool);
    fn cbm_log_control_record(message: Text, ...);
    fn cbm_cli_get_version() -> Text;
    fn cbm_daemon_runtime_process_build_fingerprint(
        pid: u64,
        out: *mut c_char,
    ) -> bool;
    #[cfg(windows)]
    fn _putenv_s(name: Text, value: Text) -> i32;
}

fn setting(key: &CStr, value: Option<&CStr>) {
    let value = value.filter(|s| !s.is_empty());
    // SAFETY: Startup sets recovery options before threads or readers exist.
    unsafe {
        #[cfg(not(windows))]
        if let Some(value) = value {
            libc::setenv(c_str(key), c_str(value), 1);
        } else {
            libc::unsetenv(c_str(key));
        }
        #[cfg(windows)]
        _putenv_s(c_str(key), c_str(value.unwrap_or(c"")));
    }
}

fn path(s: Option<&CStr>) -> CString {
    let raw = s.unwrap_or(c"").to_bytes();
    CString::new(&raw[..raw.len().min(4095)]).unwrap_or_default()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_index_set_worker_role(worker: bool, response: Text) {
    // SAFETY: The worker copies the response path at startup.
    role().response = path(unsafe { optional(response) });
    ACTIVE.store(worker, Relaxed);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_index_set_worker_role_options(
    worker: bool,
    response: Text,
    single: bool,
    marker: Text,
    quarantine: Text,
    budget: usize,
) {
    // SAFETY: The argv strings are live throughout startup.
    unsafe {
        cbm_index_set_worker_role(worker, response);
        BUDGET.store(if worker { budget } else { 0 }, Relaxed);
        if worker {
            setting(c"CBM_INDEX_SINGLE_THREAD", single.then_some(c"1"));
            setting(c"CBM_INDEX_MARKER_FILE", optional(marker));
            setting(c"CBM_INDEX_QUARANTINE_FILE", optional(quarantine));
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn cbm_index_worker_active() -> bool {
    ACTIVE.load(Relaxed)
}
#[unsafe(no_mangle)]
extern "C" fn cbm_index_worker_memory_budget_bytes() -> usize {
    BUDGET.load(Relaxed)
}
#[unsafe(no_mangle)]
extern "C" fn cbm_index_supervisor_mark_host() {
    HOST.store(true, Relaxed);
}
#[unsafe(no_mangle)]
pub(super) extern "C" fn cbm_index_supervisor_should_wrap() -> bool {
    HOST.load(Relaxed) && !cbm_index_worker_active()
}

// Role strings are set before request threads start and borrowed until the next setter.
#[unsafe(no_mangle)]
extern "C" fn cbm_index_worker_response_out() -> Text {
    nonempty(&role().response)
}
#[unsafe(no_mangle)]
extern "C" fn cbm_index_worker_publish_fence() -> Text {
    nonempty(&role().fence)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_index_set_worker_publish_fence(fence: Text) {
    let mut role = role();
    // SAFETY: The worker copies the path from its invocation.
    role.fence = path(unsafe { optional(fence) });
    role.claimed = false;
}

#[unsafe(no_mangle)]
extern "C" fn cbm_index_worker_claim_publication() -> bool {
    let mut role = role();
    let fence =
        (!role.fence.is_empty()).then_some(|| claim(&role.fence, &mut 0));
    match worker_publication(role.claimed, fence) {
        WorkerPublication::Allowed => true,
        WorkerPublication::Claimed => {
            role.claimed = true;
            log!(
                1,
                c"index.worker.publication_claimed",
                c"fence",
                &role.fence
            );
            true
        }
        failure => {
            let reason = if failure == WorkerPublication::RefusedLimit {
                c"resource_limit"
            } else {
                c"claim_failed"
            };
            log!(
                2,
                c"index.worker.publication_refused",
                c"reason",
                reason,
                c"fence",
                &role.fence
            );
            false
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_index_worker_log_begin(args: Text, repo: Text) {
    // SAFETY: The logger borrows the terminated fields through the call.
    unsafe {
        cbm_log_set_crash_durable(true);
        if LOGGED.swap(true, Relaxed) {
            return;
        }
        let pid = number(std::process::id());
        cbm_log_control_record(
            c"index.worker.start".as_ptr(),
            c"version".as_ptr(),
            cbm_cli_get_version(),
            c"build".as_ptr(),
            c_str(&role().build),
            c"pid".as_ptr(),
            c_str(&pid),
            c"repo_path".as_ptr(),
            c_str(optional(repo).unwrap_or(c"")),
            c"args".as_ptr(),
            c_str(optional(args).unwrap_or(c"")),
            null::<c_char>(),
        );
        libc::fflush(null_mut());
    }
}

#[unsafe(no_mangle)]
extern "C" fn cbm_index_supervisor_capture_build_fingerprint() -> bool {
    let mut role = role();
    if role.attempted {
        return !role.build.is_empty();
    }
    role.attempted = true;
    #[cfg(feature = "native-engine-test-seams")]
    if let Some(value) = env::<65>(c"CBM_TEST_BUILD_FINGERPRINT")
        .filter(|s| arguments::fingerprint(s))
    {
        role.build = value;
        return true;
    }
    let mut out = [0; 65];
    // SAFETY: The daemon writes 64 hexadecimal bytes and a terminator.
    unsafe {
        if !cbm_daemon_runtime_process_build_fingerprint(
            std::process::id().into(),
            out.as_mut_ptr(),
        ) {
            return false;
        }
        role.build = CStr::from_ptr(out.as_ptr()).to_owned();
    }
    true
}
#[unsafe(no_mangle)]
extern "C" fn cbm_index_supervisor_build_fingerprint() -> Text {
    nonempty(&role().build)
}
pub(super) fn build() -> CString {
    role().build.clone()
}

#[cfg(feature = "native-engine-test-seams")]
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_index_supervisor_set_build_fingerprint_for_test(
    value: Text,
) {
    // SAFETY: The test lends the value for validation and copying.
    if let Some(value) =
        unsafe { optional(value) }.filter(|s| arguments::fingerprint(s))
    {
        let mut role = role();
        role.attempted = true;
        role.build = value.to_owned();
    }
}

#[repr(C)]
#[derive(Default)]
struct Invocation {
    build: Text,
    args: Text,
    response: Text,
    single: bool,
    marker: Text,
    quarantine: Text,
    budget: usize,
    fence: Text,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_index_worker_parse_process_argv(
    argc: i32,
    argv: *const Text,
    out: *mut Invocation,
) -> i32 {
    // SAFETY: The process lends argc slots and the returned invocation borrows their strings.
    unsafe {
        if !out.is_null() {
            out.write(Invocation::default());
            written(out, 1);
        }
        if argc <= 1 || argv.is_null() {
            return 0;
        }
        let args = std::slice::from_raw_parts(argv, argc as usize)
            .iter()
            .map(|&p| optional(p))
            .collect::<Vec<_>>();
        if !args[1..].contains(&Some(c"--index-worker")) {
            return 0;
        }
        if out.is_null() {
            return 2;
        }
        let Some(v) = arguments::parse(&args) else {
            return 2;
        };
        let current = build();
        if current.is_empty() {
            return 3;
        }
        if current.as_c_str() != v.build {
            return 4;
        }
        out.write(Invocation {
            build: c_str(v.build),
            args: c_str(v.args),
            response: c_str(v.response),
            single: v.single,
            marker: v.marker.map_or(null(), c_str),
            quarantine: v.quarantine.map_or(null(), c_str),
            budget: v.budget,
            fence: v.fence.map_or(null(), c_str),
        });
        written(out, 1);
    }
    1
}

#[unsafe(no_mangle)]
extern "C" fn cbm_index_worker_argv_status_message(status: i32) -> Text {
    c_str(match status{
 1=>c"worker invocation accepted",
 2=>c"invalid internal worker arguments",
 3=>c"worker executable fingerprint could not be verified",
 4=>c"worker executable build conflicts with its supervisor; close all CBM sessions and retry",
 _=>c"not an internal worker invocation",
 })
}

#[cfg(all(test, unix, feature = "c-backend"))]
#[path = "supervisor_test.rs"]
mod supervisor_test;
