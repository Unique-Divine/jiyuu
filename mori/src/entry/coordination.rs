//! Retry and cleanup policy for native account-wide coordination handles.

use std::ffi::{c_char, c_int, c_void};
use std::ptr;

const CLEANUP_MS: u64 = 500;
const CONTENTION_MS: u64 = 120000;
const PATH_CAP: usize = 4096;

type Handle = *mut c_void;
type Release = unsafe extern "C" fn(*mut Handle) -> c_int;

unsafe extern "C" {
    fn cbm_now_ms() -> u64;
    fn cbm_entry_coordination_cleanup_fail_stop(component: *const c_char) -> !;
    fn cbm_daemon_ipc_local_transition_try_acquire(
        endpoint: *const c_void,
        transition: *mut Handle,
    ) -> c_int;
    fn cbm_daemon_ipc_local_transition_try_release(
        transition: *mut Handle,
    ) -> c_int;
    fn cbm_version_cohort_lease_release(lease: *mut Handle) -> c_int;
    fn cbm_version_cohort_manager_free(manager: *mut Handle) -> c_int;
    fn cbm_project_lock_lease_release(lease: *mut Handle) -> c_int;
    fn cbm_project_lock_manager_free(manager: *mut Handle) -> c_int;
    fn cbm_canonical_path(
        path: *const c_char,
        out: *mut c_char,
        size: usize,
    ) -> c_int;
    fn cbm_safe_getenv(
        name: *const c_char,
        buffer: *mut c_char,
        size: usize,
        fallback: *const c_char,
    ) -> *const c_char;
    fn cbm_daemon_application_client_set_context(
        client: Handle,
        root: *const c_char,
        allowed: *const c_char,
        tool_profile: c_int,
        hook_event: *const c_char,
        hook_dialect: *const c_char,
        timeout_ms: u32,
    ) -> c_int;
}

fn now() -> u64 {
    // SAFETY: native monotonic clock requires no caller-owned state.
    unsafe { cbm_now_ms() }
}

fn sleep_ms(ms: u32) {
    // SAFETY: the platform sleep calls take only a bounded duration.
    unsafe {
        #[cfg(unix)]
        libc::usleep(ms * 1000);
        #[cfg(windows)]
        windows_sys::Win32::System::Threading::Sleep(ms);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_local_transition_acquire(
    endpoint: *const c_void,
    feedback: *mut libc::FILE,
    transition: *mut Handle,
) -> c_int {
    let ceiling = now().saturating_add(CONTENTION_MS);
    let mut waiting_reported = false;
    loop {
        // SAFETY: native caller supplies its endpoint and writable handle slot.
        let status = unsafe {
            cbm_daemon_ipc_local_transition_try_acquire(endpoint, transition)
        };
        if status != 0 {
            return status;
        }
        if now() >= ceiling {
            return 0;
        }
        if !feedback.is_null() && !waiting_reported {
            // SAFETY: optional feedback is an open C output stream.
            unsafe {
                libc::fputs(
                    c"Waiting for CBM startup coordination...\n".as_ptr(),
                    feedback,
                );
                libc::fflush(feedback);
            }
            waiting_reported = true;
        }
        sleep_ms(10);
    }
}

unsafe fn close(
    handle: *mut Handle,
    release: Release,
    component: &std::ffi::CStr,
) -> bool {
    let deadline = now().saturating_add(CLEANUP_MS);
    let mut ok = true;
    // SAFETY: native caller supplies a live handle slot or NULL. The release
    // function may consume the handle and clear that slot.
    unsafe {
        while !handle.is_null() && !(*handle).is_null() {
            if release(handle) != 0 {
                ok = false;
            }
            if !(*handle).is_null() {
                if now() >= deadline {
                    cbm_entry_coordination_cleanup_fail_stop(component.as_ptr());
                }
                sleep_ms(1);
            }
        }
    }
    ok
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_version_cohort_close(
    lease: *mut Handle,
    manager: *mut Handle,
) -> bool {
    // SAFETY: both native slots remain live. Attempt both releases even if the first reports failure.
    unsafe {
        let lease_ok = close(
            lease,
            cbm_version_cohort_lease_release,
            c"cohort_lease_cleanup",
        );
        let manager_ok = close(
            manager,
            cbm_version_cohort_manager_free,
            c"cohort_manager_cleanup",
        );
        lease_ok && manager_ok
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_project_lock_manager_close(
    manager: *mut Handle,
) -> bool {
    // SAFETY: the native manager slot remains live during release.
    unsafe {
        close(
            manager,
            cbm_project_lock_manager_free,
            c"project_lock_manager_cleanup",
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_project_lock_release_fully(lease: *mut Handle) {
    // SAFETY: the native lease slot remains live during release.
    unsafe {
        close(
            lease,
            cbm_project_lock_lease_release,
            c"project_lock_cleanup",
        )
    };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_local_transition_close(
    transition: *mut Handle,
) -> bool {
    let ceiling = now().saturating_add(CONTENTION_MS);
    let mut error_deadline = now().saturating_add(CLEANUP_MS);
    // SAFETY: native caller supplies a writable transition slot or NULL.
    unsafe {
        while !transition.is_null() && !(*transition).is_null() {
            let status = cbm_daemon_ipc_local_transition_try_release(transition);
            if !(*transition).is_null() {
                let time = now();
                if time >= ceiling || (status < 0 && time >= error_deadline) {
                    cbm_entry_coordination_cleanup_fail_stop(
                        c"local_transition_cleanup".as_ptr(),
                    );
                }
                // Busy teardown retains the native claim while another startup completes.
                if status == 0 {
                    error_deadline = now().saturating_add(CLEANUP_MS);
                }
                sleep_ms(if status == 0 { 10 } else { 1 });
            }
        }
    }
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_session_context(
    preferred: *const c_char,
    root_out: *mut c_char,
    allowed_out: *mut c_char,
    allowed_ptr: *mut *const c_char,
) -> bool {
    if root_out.is_null() || allowed_out.is_null() || allowed_ptr.is_null() {
        return false;
    }
    // SAFETY: the caller supplies readable strings and two writable PATH_CAP buffers.
    unsafe {
        let root = if preferred.is_null() || *preferred == 0 {
            c".".as_ptr()
        } else {
            preferred
        };
        if cbm_canonical_path(root, root_out, PATH_CAP) == 0 {
            return false;
        }
        let mut configured = [0u8; PATH_CAP];
        let allowed = cbm_safe_getenv(
            c"CBM_ALLOWED_ROOT".as_ptr(),
            configured.as_mut_ptr().cast(),
            configured.len(),
            ptr::null(),
        );
        if !allowed.is_null() && *allowed != 0 {
            if cbm_canonical_path(allowed, allowed_out, PATH_CAP) == 0 {
                return false;
            }
            crate::ffi_output::write(allowed_ptr, allowed_out.cast_const());
        } else {
            crate::ffi_output::write(allowed_out, 0);
            crate::ffi_output::write(allowed_ptr, ptr::null());
        }
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_set_client_context(
    client: Handle,
    preferred: *const c_char,
    tool_profile: c_int,
    hook_event: *const c_char,
    hook_dialect: *const c_char,
    timeout_ms: u32,
) -> bool {
    let mut root = [0u8; PATH_CAP];
    let mut allowed = [0u8; PATH_CAP];
    let mut allowed_ptr = ptr::null();
    // SAFETY: the native call borrows the resolved paths and the live client;
    // both local output buffers remain live until it returns.
    unsafe {
        cbm_rust_session_context(
            preferred,
            root.as_mut_ptr().cast(),
            allowed.as_mut_ptr().cast(),
            &mut allowed_ptr,
        ) && cbm_daemon_application_client_set_context(
            client,
            root.as_ptr().cast(),
            allowed_ptr,
            tool_profile,
            hook_event,
            hook_dialect,
            timeout_ms,
        ) == 1
    }
}
