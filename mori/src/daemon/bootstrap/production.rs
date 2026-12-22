//! The real operations behind a client's startup attempt.

use std::cell::Cell;
use std::ffi::{CStr, c_int, c_void};
use std::ptr::null_mut;

use super::*;

// cbm_version_cohort_daemon_presence_t
const DAEMON_ABSENT: c_int = 0;
const DAEMON_COORDINATED: c_int = 1;

unsafe extern "C" {
    pub(crate) fn cbm_version_cohort_manager_new(
        endpoint: *mut c_void,
    ) -> Native;
    pub(crate) fn cbm_version_cohort_acquire(
        manager: Native,
        identity: *const BuildIdentity,
        deadline_ms: u64,
        lease: *mut Native,
        conflict: *mut Conflict,
    ) -> c_int;
    pub(crate) fn cbm_version_cohort_log_conflict(
        conflict: *const Conflict,
    ) -> bool;
    pub(crate) fn cbm_version_cohort_lease_release(lease: *mut Native) -> c_int;
    pub(crate) fn cbm_version_cohort_manager_free(manager: *mut Native)
    -> c_int;
    fn cbm_version_cohort_daemon_claim_presence(manager: Native) -> c_int;
    fn cbm_daemon_ipc_lifetime_reservation_probe(
        endpoint: *const c_void,
    ) -> c_int;
    fn cbm_daemon_runtime_client_connect(
        endpoint: *const c_void,
        identity: *const c_void,
        timeout_ms: u32,
        result: *mut ConnectResult,
    ) -> Native;
    fn cbm_daemon_ipc_startup_lock_try_acquire(
        endpoint: *const c_void,
        lock: *mut Native,
    ) -> c_int;
    fn cbm_daemon_ipc_startup_lock_prepare_handoff(lock: Native) -> bool;
    fn cbm_daemon_ipc_startup_lock_release(lock: *mut Native) -> bool;
}

struct Cohort {
    manager: Native,
    lease: Native,
}

/// Lives for one execute call on one thread. The callbacks borrow it.
pub(super) struct Context {
    /// Manager of the cohort that this attempt holds.
    manager: Cell<Native>,
    #[cfg(target_os = "macos")]
    spawn_error: Cell<c_int>,
}

impl Default for Context {
    fn default() -> Self {
        Self {
            manager: Cell::new(null_mut()),
            #[cfg(target_os = "macos")]
            spawn_error: Cell::new(0),
        }
    }
}

pub(super) fn ops(context: &Context) -> Ops {
    #[cfg(feature = "native-engine-test-seams")]
    let spawn_daemon = test_seams::spawn();
    #[cfg(not(feature = "native-engine-test-seams"))]
    let spawn_daemon = spawn;
    Ops {
        context: (&raw const *context).cast_mut().cast(),
        cohort_acquire: Some(cohort_acquire),
        cohort_release: Some(cohort_release),
        probe: Some(probe),
        startup_lock_try_acquire: Some(lock_try_acquire),
        startup_lock_prepare_handoff: Some(lock_prepare_handoff),
        startup_lock_release: Some(lock_release),
        spawn_daemon: Some(spawn_daemon),
        visible_diagnostic: Some(show),
        start_failure_probe: Some(start_failure_probe),
    }
}

unsafe fn context<'a>(context: Native) -> &'a Context {
    // SAFETY: ops() stored a Context that outlives every callback.
    unsafe { &*context.cast::<Context>() }
}

fn free_manager(mut manager: Native) -> c_int {
    let mut status = 0;
    if !manager.is_null()
        && !released_in_time(|| {
            status = unsafe {
                cbm_version_cohort_manager_free(lend_mut(&mut manager))
            };
            manager.is_null()
        })
    {
        cleanup_fail_stop("cohort_manager_cleanup");
    }
    status
}

unsafe extern "C" fn cohort_acquire(
    opaque: Native,
    endpoint: *const c_void,
    identity: *const BuildIdentity,
    deadline_ms: u64,
    cohort_out: *mut Native,
    conflict_out: *mut Conflict,
) -> c_int {
    // SAFETY: The state machine supplies live arguments and output slots.
    unsafe {
        let manager = cbm_version_cohort_manager_new(endpoint.cast_mut());
        if manager.is_null() {
            return COHORT_IO;
        }
        let mut lease = null_mut();
        let status = cbm_version_cohort_acquire(
            manager,
            identity,
            deadline_ms,
            lend_mut(&mut lease),
            conflict_out,
        );
        if status == COHORT_CONFLICT {
            cbm_version_cohort_log_conflict(conflict_out);
        }
        if status == COHORT_OK || !lease.is_null() {
            context(opaque).manager.set(manager);
            let cohort = Box::new(Cohort { manager, lease });
            cohort_out.write(Box::into_raw(cohort).cast());
            return status;
        }
        if free_manager(manager) == 0 {
            status
        } else {
            COHORT_IO
        }
    }
}

unsafe extern "C" fn cohort_release(opaque: Native, cohort: Native) {
    // SAFETY: cohort_acquire created this box, and it is released once.
    let mut cohort = unsafe { Box::from_raw(cohort.cast::<Cohort>()) };
    if !cohort.lease.is_null()
        && !released_in_time(|| {
            unsafe {
                cbm_version_cohort_lease_release(lend_mut(&mut cohort.lease))
            };
            cohort.lease.is_null()
        })
    {
        cleanup_fail_stop("cohort_lease_cleanup");
    }
    free_manager(cohort.manager);
    unsafe { context(opaque) }.manager.set(null_mut());
}

unsafe extern "C" fn probe(
    opaque: Native,
    endpoint: *const c_void,
    identity: *const BuildIdentity,
    timeout_ms: u32,
    client_out: *mut Native,
    result_out: *mut ConnectResult,
) -> c_int {
    // SAFETY: The state machine holds the cohort and lends live arguments.
    unsafe {
        let manager = context(opaque).manager.get();
        if manager.is_null() {
            return PROBE_ERROR;
        }
        match cbm_version_cohort_daemon_claim_presence(manager) {
            DAEMON_COORDINATED => {}
            // Two independent signals prove absence, so do not spend the
            // connect timeout on it.
            DAEMON_ABSENT => {
                match cbm_daemon_ipc_lifetime_reservation_probe(endpoint) {
                    0 => return PROBE_UNAVAILABLE,
                    1 => {}
                    _ => return PROBE_ERROR,
                }
            }
            _ => return PROBE_ERROR,
        }
        let client = cbm_daemon_runtime_client_connect(
            endpoint,
            identity.cast(),
            timeout_ms,
            result_out,
        );
        client_out.write(client);
        if !client.is_null() {
            return PROBE_CONNECTED;
        }
        // The owner may have changed during the connect, so look again before
        // deciding between a daemon that is cleaning up and no daemon.
        let lifetime = match cbm_version_cohort_daemon_claim_presence(manager) {
            DAEMON_COORDINATED => 1,
            DAEMON_ABSENT => cbm_daemon_ipc_lifetime_reservation_probe(endpoint),
            _ => return PROBE_ERROR,
        };
        classify_failed_connect(&*result_out, lifetime)
    }
}

unsafe extern "C" fn lock_try_acquire(
    _context: Native,
    endpoint: *const c_void,
    lock_out: *mut Native,
) -> c_int {
    unsafe { cbm_daemon_ipc_startup_lock_try_acquire(endpoint, lock_out) }
}

unsafe extern "C" fn lock_prepare_handoff(
    _context: Native,
    lock: Native,
) -> bool {
    unsafe { cbm_daemon_ipc_startup_lock_prepare_handoff(lock) }
}

unsafe extern "C" fn lock_release(_context: Native, lock: *mut Native) -> bool {
    unsafe { cbm_daemon_ipc_startup_lock_release(lock) }
}

unsafe extern "C" fn start_failure_probe(
    _context: Native,
    endpoint: *const c_void,
    not_before_s: u64,
    out: *mut StartFailure,
) -> c_int {
    unsafe { start_failure::read_current(endpoint, not_before_s, out) }
}

unsafe extern "C" fn show(opaque: Native, message: *const c_char) {
    // SAFETY: The state machine lends its message buffer.
    let message = unsafe { CStr::from_ptr(message) }.to_bytes();
    #[cfg(target_os = "macos")]
    {
        let error = unsafe { context(opaque) }.spawn_error.get();
        if error != 0 {
            let reason = unsafe { CStr::from_ptr(libc::strerror(error)) };
            return diagnostic(
                &[message, b" (daemon launch: ", reason.to_bytes(), b")"]
                    .concat(),
            );
        }
    }
    let _ = opaque;
    diagnostic(message);
}

/// The daemon must not outlive its launcher's descriptors, terminal or signal
/// mask, and the launch goes through no shell.
unsafe fn detached_spec<'a>(spec: *const LaunchSpec) -> Option<&'a LaunchSpec> {
    // SAFETY: The state machine lends one spec for the call.
    unsafe { spec.as_ref() }.filter(|spec| {
        spec.detached && !spec.inherit_standard_handles && !spec.use_shell
    })
}

fn wait_for(pid: libc::pid_t) -> Option<c_int> {
    let mut status = 0;
    loop {
        // SAFETY: pid is an unreaped child of this process.
        let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
        if waited == pid {
            return Some(status);
        }
        let error = std::io::Error::last_os_error();
        if waited >= 0 || error.raw_os_error() != Some(libc::EINTR) {
            return None;
        }
    }
}

/// Fork twice, so the daemon belongs to init and to no terminal.
#[cfg(not(target_os = "macos"))]
unsafe extern "C" fn spawn(_context: Native, spec: *const LaunchSpec) -> bool {
    let Some(spec) = (unsafe { detached_spec(spec) }) else {
        return false;
    };
    // SAFETY: Another thread may hold any lock at fork, so both children make
    // only system calls on memory that is already set up. They never return.
    let child = unsafe {
        let child = libc::fork();
        if child == 0 {
            if libc::setsid() < 0 {
                libc::_exit(127);
            }
            match libc::fork() {
                0 => exec_daemon(spec),
                -1 => libc::_exit(127),
                _ => libc::_exit(0),
            }
        }
        child
    };
    child > 0
        && wait_for(child).is_some_and(|status| {
            libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0
        })
}

#[cfg(not(target_os = "macos"))]
unsafe fn exec_daemon(spec: &LaunchSpec) -> ! {
    // SAFETY: See spawn. The argument strings were set up before the fork.
    unsafe {
        libc::umask(0o077);
        let mut empty = zeroed();
        libc::sigemptyset(&mut empty);
        libc::sigprocmask(libc::SIG_SETMASK, &empty, null_mut());
        let device = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
        if device < 0
            || libc::dup2(device, libc::STDIN_FILENO) < 0
            || libc::dup2(device, libc::STDOUT_FILENO) < 0
            || libc::dup2(device, libc::STDERR_FILENO) < 0
        {
            libc::_exit(127);
        }
        let mut limit = libc::sysconf(libc::_SC_OPEN_MAX);
        if !(0..=1_048_576).contains(&limit) {
            limit = 65536;
        }
        for descriptor in 3..limit as c_int {
            libc::close(descriptor);
        }
        libc::execv(spec.executable_path, spec.argv.as_ptr());
        libc::_exit(127)
    }
}

/// Use posix_spawn. macOS does not allow library calls between fork and exec
/// once another thread may hold a libc lock, and posix_spawn can start the
/// session and close descriptors in one step. A launch error is known at once.
#[cfg(target_os = "macos")]
unsafe extern "C" fn spawn(opaque: Native, spec: *const LaunchSpec) -> bool {
    let error = unsafe { &context(opaque).spawn_error };
    error.set(0);
    let Some(spec) = (unsafe { detached_spec(spec) }) else {
        return false;
    };
    let Some(launched) = (unsafe { posix_spawn(spec) }) else {
        return false;
    };
    let daemon = match launched {
        Ok(daemon) => daemon,
        Err(status) => {
            error.set(status);
            return false;
        }
    };
    // Reap a daemon that dies while this client is still running.
    let reaper = std::thread::Builder::new().spawn(move || wait_for(daemon));
    if reaper.is_err() {
        // SAFETY: daemon is this process's unreaped child.
        unsafe { libc::kill(daemon, libc::SIGKILL) };
        wait_for(daemon);
        error.set(libc::EAGAIN);
        return false;
    }
    true
}

/// `None` means that the spawn state could not be set up.
#[cfg(target_os = "macos")]
unsafe fn posix_spawn(spec: &LaunchSpec) -> Option<Result<libc::pid_t, c_int>> {
    const POSIX_SPAWN_SETSID: c_int = 0x0400;
    const FLAGS: c_int = libc::POSIX_SPAWN_SETSIGMASK
        | POSIX_SPAWN_SETSID
        | libc::POSIX_SPAWN_CLOEXEC_DEFAULT;
    // SAFETY: Each object is initialized before use and destroyed once.
    unsafe {
        let mut actions = zeroed();
        if libc::posix_spawn_file_actions_init(&mut actions) != 0 {
            return None;
        }
        let mut result = None;
        let mut attributes = zeroed();
        let opened = (0..=2).all(|descriptor| {
            libc::posix_spawn_file_actions_addopen(
                &mut actions,
                descriptor,
                c"/dev/null".as_ptr(),
                libc::O_RDWR,
                0,
            ) == 0
        });
        if opened && libc::posix_spawnattr_init(&mut attributes) == 0 {
            let mut empty = zeroed();
            libc::sigemptyset(&mut empty);
            if libc::posix_spawnattr_setsigmask(&mut attributes, &empty) == 0
                && libc::posix_spawnattr_setflags(
                    &mut attributes,
                    FLAGS as libc::c_short,
                ) == 0
            {
                let mut daemon = 0;
                let status = libc::posix_spawn(
                    &mut daemon,
                    spec.executable_path,
                    &actions,
                    &attributes,
                    spec.argv.as_ptr().cast(),
                    (*libc::_NSGetEnviron()).cast_const(),
                );
                result =
                    Some(if status == 0 { Ok(daemon) } else { Err(status) });
            }
            libc::posix_spawnattr_destroy(&mut attributes);
        }
        libc::posix_spawn_file_actions_destroy(&mut actions);
        result
    }
}

#[cfg(feature = "native-engine-test-seams")]
mod test_seams {
    use std::sync::Mutex;

    use super::*;

    type Spawn = unsafe extern "C" fn(Native, *const LaunchSpec) -> bool;

    /// The replacement and the address of its context.
    static OVERRIDE: Mutex<Option<(Spawn, usize)>> = Mutex::new(None);

    pub(super) fn spawn() -> Spawn {
        if OVERRIDE.lock().unwrap().is_some() {
            replaced
        } else {
            super::spawn
        }
    }

    unsafe extern "C" fn replaced(
        _context: Native,
        spec: *const LaunchSpec,
    ) -> bool {
        // Copy it out: the replacement may fork a child that uses this lock.
        let replacement = *OVERRIDE.lock().unwrap();
        replacement.is_some_and(|(spawn, context)| {
            // SAFETY: The test keeps its context alive while it is set.
            unsafe { spawn(context as Native, spec) }
        })
    }

    #[unsafe(no_mangle)]
    extern "C" fn cbm_daemon_bootstrap_spawn_override_set_for_test(
        spawn: Option<Spawn>,
        context: Native,
    ) {
        *OVERRIDE.lock().unwrap() = spawn.map(|spawn| (spawn, context as usize));
    }
}
