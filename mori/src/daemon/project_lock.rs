//! Project mutation leases shared by the daemon, local CLI, and index worker.

use std::{
    alloc::{Layout, alloc},
    ffi::{CStr, c_char, c_int, c_void},
    ptr,
};

// Match the mode and status values in foundation/private_file_lock.h.
const SHARED: c_int = 1;
const EXCLUSIVE: c_int = 2;
const OK: c_int = 0;
const UNSAFE: c_int = 2;
const IO: c_int = 3;

const PROJECT_SET_KEY: &CStr = c"cbm-project-set-v1";
const PROJECT_KEY_PREFIX: &[u8] = b"cbm-project-v1:";
const PROJECT_KEY_CAP: usize = 4096;

#[repr(C)]
pub(crate) struct Endpoint {
    _opaque: [u8; 0],
}

#[repr(C)]
struct Directory {
    _opaque: [u8; 0],
}

#[repr(C)]
struct Registry {
    _opaque: [u8; 0],
}

#[repr(C)]
struct NativeLease {
    _opaque: [u8; 0],
}

// C's atomic cancellation token stays opaque and is only accessed by the registry.
type CancelToken = c_void;

unsafe extern "C" {
    fn cbm_daemon_ipc_private_lock_directory_new(
        endpoint: *const Endpoint,
        out: *mut *mut Directory,
    ) -> c_int;
    fn cbm_private_lock_directory_close(directory: *mut Directory);
    fn cbm_lock_registry_new(directory: *mut Directory) -> *mut Registry;
    fn cbm_lock_registry_free(registry: *mut *mut Registry) -> c_int;
    fn cbm_lock_registry_acquire(
        registry: *mut Registry,
        key: *const c_char,
        mode: c_int,
        deadline_ms: u64,
        token: *const CancelToken,
        out: *mut *mut NativeLease,
    ) -> c_int;
    fn cbm_lock_registry_try_acquire(
        registry: *mut Registry,
        key: *const c_char,
        mode: c_int,
        out: *mut *mut NativeLease,
    ) -> c_int;
    fn cbm_lock_lease_release(lease: *mut *mut NativeLease) -> c_int;
}

struct Manager {
    directory: *mut Directory,
    registry: *mut Registry,
}

struct Lease {
    project: *mut NativeLease,
    project_set: *mut NativeLease,
}

// These two handle types are nonempty. Preserve recoverable allocation failure
// at the C boundary. The caller can dispose a successful allocation with Box.
fn allocate_handle<T>(value: T) -> *mut T {
    let handle = unsafe { alloc(Layout::new::<T>()).cast::<T>() };
    if !handle.is_null() {
        unsafe { handle.write(value) };
    }
    handle
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_project_lock_manager_new(
    endpoint: *const Endpoint,
) -> *mut Manager {
    let mut directory = ptr::null_mut();
    // SAFETY: The caller lends the endpoint. The output is owned on return.
    let status = unsafe {
        cbm_daemon_ipc_private_lock_directory_new(endpoint, &mut directory)
    };
    if directory.is_null() {
        return ptr::null_mut();
    }
    if status == OK {
        let manager = allocate_handle(Manager {
            directory,
            registry: ptr::null_mut(),
        });
        if !manager.is_null() {
            let registry = unsafe { cbm_lock_registry_new(directory) };
            if !registry.is_null() {
                unsafe { (*manager).registry = registry };
                return manager;
            }
            unsafe { drop(Box::from_raw(manager)) };
        }
    }
    unsafe { cbm_private_lock_directory_close(directory) };
    ptr::null_mut()
}

impl Lease {
    // Keep the set lease while a project lease still needs cleanup. A native
    // release can report IO and consume the handle, so check both results.
    fn release(&mut self) -> c_int {
        let mut status = OK;
        for lease in [&mut self.project, &mut self.project_set] {
            if !lease.is_null() {
                let released = unsafe { cbm_lock_lease_release(lease) };
                if !lease.is_null() {
                    return IO;
                }
                if released != OK {
                    status = released;
                }
            }
        }
        status
    }

    fn is_released(&self) -> bool {
        self.project.is_null() && self.project_set.is_null()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_project_lock_lease_release(
    lease_io: *mut *mut Lease,
) -> c_int {
    // SAFETY: A non-null output slot is writable and owns any lease it contains.
    let Some(slot) = (unsafe { lease_io.as_mut() }) else {
        return IO;
    };
    let Some(lease) = (unsafe { slot.as_mut() }) else {
        return IO;
    };
    let status = lease.release();
    if lease.is_released() {
        unsafe { drop(Box::from_raw(*slot)) };
        *slot = ptr::null_mut();
    }
    status
}

#[derive(Clone, Copy)]
enum Acquire {
    Try,
    Wait {
        deadline_ms: u64,
        token: *const CancelToken,
    },
}

impl Acquire {
    unsafe fn lock(
        self,
        registry: *mut Registry,
        key: &CStr,
        mode: c_int,
        out: &mut *mut NativeLease,
    ) -> c_int {
        // SAFETY: The caller lends the registry and any token for the call.
        unsafe {
            match self {
                Self::Try => cbm_lock_registry_try_acquire(
                    registry,
                    key.as_ptr(),
                    mode,
                    out,
                ),
                Self::Wait { deadline_ms, token } => cbm_lock_registry_acquire(
                    registry,
                    key.as_ptr(),
                    mode,
                    deadline_ms,
                    token,
                    out,
                ),
            }
        }
    }
}

unsafe fn acquire(
    manager: *mut Manager,
    project: *const c_char,
    request: Acquire,
    lease_out: *mut *mut Lease,
) -> c_int {
    // SAFETY: The caller supplies an exclusive output slot and lends the
    // manager, project name, and optional token for the call.
    let Some(out) = (unsafe { lease_out.as_mut() }) else {
        return UNSAFE;
    };
    *out = ptr::null_mut();
    if manager.is_null() || project.is_null() {
        return UNSAFE;
    }
    let registry = unsafe { (*manager).registry };
    if registry.is_null() {
        return UNSAFE;
    }
    let mut key = [0; PROJECT_KEY_CAP];
    let prefix_len = PROJECT_KEY_PREFIX.len();
    key[..prefix_len].copy_from_slice(PROJECT_KEY_PREFIX);
    // Read only until the terminator or until the key can no longer fit.
    for (index, slot) in key[prefix_len..].iter_mut().enumerate() {
        let byte = unsafe { project.cast::<u8>().add(index).read() };
        if byte == 0 {
            break;
        }
        *slot = byte.to_ascii_lowercase();
    }
    let Ok(key) = CStr::from_bytes_until_nul(&key) else {
        return UNSAFE;
    };
    let name = &key.to_bytes()[prefix_len..];
    if name.is_empty() {
        return UNSAFE;
    }
    let wildcard = name == b"*";

    let handle = allocate_handle(Lease {
        project: ptr::null_mut(),
        project_set: ptr::null_mut(),
    });
    if handle.is_null() {
        return IO;
    }
    let lease = unsafe { &mut *handle };
    let set_mode = if wildcard { EXCLUSIVE } else { SHARED };
    let mut status = unsafe {
        request.lock(registry, PROJECT_SET_KEY, set_mode, &mut lease.project_set)
    };
    if status == OK && !wildcard {
        status = unsafe {
            request.lock(registry, key, EXCLUSIVE, &mut lease.project)
        };
    }
    if status == OK {
        *out = handle;
        return OK;
    }

    let cleanup = lease.release();
    if lease.is_released() {
        unsafe { drop(Box::from_raw(handle)) };
    } else {
        *out = handle;
        return IO;
    }
    if cleanup == OK { status } else { IO }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_project_lock_acquire(
    manager: *mut Manager,
    project: *const c_char,
    deadline_ms: u64,
    token: *const CancelToken,
    lease_out: *mut *mut Lease,
) -> c_int {
    unsafe {
        acquire(
            manager,
            project,
            Acquire::Wait { deadline_ms, token },
            lease_out,
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_project_lock_try_acquire(
    manager: *mut Manager,
    project: *const c_char,
    lease_out: *mut *mut Lease,
) -> c_int {
    unsafe { acquire(manager, project, Acquire::Try, lease_out) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_project_lock_manager_free(
    manager_io: *mut *mut Manager,
) -> c_int {
    // SAFETY: The caller owns the slot and must coordinate teardown with users
    // of the manager. The registry refuses teardown with live work.
    let Some(slot) = (unsafe { manager_io.as_mut() }) else {
        return IO;
    };
    let manager = *slot;
    if manager.is_null() {
        return IO;
    }
    let mut registry = unsafe { (*manager).registry };
    let status = unsafe { cbm_lock_registry_free(&mut registry) };
    if status == OK {
        unsafe {
            cbm_private_lock_directory_close((*manager).directory);
            drop(Box::from_raw(manager));
        }
        *slot = ptr::null_mut();
    }
    status
}

#[cfg(all(test, feature = "c-backend"))]
mod tests {
    use super::*;
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    unsafe extern "C" {
        fn cbm_daemon_ipc_endpoint_new(
            instance_key: *const c_char,
            runtime_parent: *const c_char,
        ) -> *mut Endpoint;
        fn cbm_daemon_ipc_endpoint_free(endpoint: *mut Endpoint);
        fn cbm_lock_registry_fail_next_native_release_step_for_test(
            registry: *mut Registry,
            handle: c_int,
            step: c_int,
        ) -> bool;
    }

    #[test]
    fn project_lease_checks_key_limits_and_retains_failed_cleanup() {
        const BUSY: c_int = 1;
        const RELEASE_RW: c_int = 1;
        const RELEASE_UNLOCK: c_int = 1;
        let path = std::env::temp_dir().join("mori-lease.XXXXXX");
        let mut template = CString::new(path.as_os_str().as_bytes())
            .unwrap()
            .into_bytes_with_nul();
        // SAFETY: The writable template ends in six Xs and a NUL.
        let path = unsafe { libc::mkdtemp(template.as_mut_ptr().cast()) };
        assert!(!path.is_null());
        // SAFETY: The template remains live, and all endpoint, manager, and
        // lease handles are acquired and released within this fixture.
        unsafe {
            let endpoint =
                cbm_daemon_ipc_endpoint_new(c"0123456789abcdef".as_ptr(), path);
            assert!(!endpoint.is_null());
            let mut owner = cbm_project_lock_manager_new(endpoint);
            let mut contender = cbm_project_lock_manager_new(endpoint);
            assert!(!owner.is_null());
            assert!(!contender.is_null());

            let max = CString::new(vec![b'A'; 4080]).unwrap();
            let too_long = CString::new(vec![b'A'; 4081]).unwrap();
            let mut lease = ptr::null_mut();
            assert_eq!(
                cbm_project_lock_try_acquire(owner, max.as_ptr(), &mut lease),
                OK
            );
            assert!(!lease.is_null());
            assert_eq!(cbm_project_lock_lease_release(&mut lease), OK);
            assert!(lease.is_null());
            assert_eq!(
                cbm_project_lock_try_acquire(
                    owner,
                    too_long.as_ptr(),
                    &mut lease
                ),
                UNSAFE
            );
            assert!(lease.is_null());

            let project = c"sample".as_ptr();
            assert_eq!(
                cbm_project_lock_try_acquire(owner, project, ptr::null_mut()),
                UNSAFE
            );
            assert_eq!(
                cbm_project_lock_try_acquire(owner, project, &mut lease),
                OK
            );

            let mut cleanup = ptr::null_mut();
            assert_eq!(
                cbm_project_lock_try_acquire(contender, project, &mut cleanup),
                BUSY
            );
            assert!(cleanup.is_null());
            // The second acquire loses the same project lock, then faults
            // while releasing its shared project-set lease.
            assert!(cbm_lock_registry_fail_next_native_release_step_for_test(
                (*contender).registry,
                RELEASE_RW,
                RELEASE_UNLOCK,
            ));
            assert_eq!(
                cbm_project_lock_try_acquire(contender, project, &mut cleanup),
                IO
            );
            assert!(!cleanup.is_null());
            assert_eq!(cbm_project_lock_lease_release(&mut cleanup), IO);
            assert!(cleanup.is_null());
            assert_eq!(cbm_project_lock_lease_release(&mut lease), OK);
            assert_eq!(cbm_project_lock_manager_free(&mut contender), OK);
            assert_eq!(cbm_project_lock_manager_free(&mut owner), OK);
            cbm_daemon_ipc_endpoint_free(endpoint);

            let path =
                std::ffi::OsStr::from_bytes(CStr::from_ptr(path).to_bytes());
            std::fs::remove_dir_all(path).unwrap();
        }
    }

    #[test]
    fn instances_coordinate_aliases_and_wildcards() {
        const BUSY: c_int = 1;
        let dir = crate::daemon_test::TempDir::new();
        // SAFETY: the endpoint outlives both managers and every lease is
        // released before its manager. The project keys are static.
        unsafe {
            let endpoint = cbm_daemon_ipc_endpoint_new(
                c"0123456789abcdef".as_ptr(),
                dir.path("").as_ptr(),
            );
            assert!(!endpoint.is_null());
            let mut first = cbm_project_lock_manager_new(endpoint);
            let mut second = cbm_project_lock_manager_new(endpoint);
            assert!(!first.is_null() && !second.is_null());
            let mut foo = ptr::null_mut();
            let mut alias = ptr::null_mut();
            let mut bar = ptr::null_mut();
            assert_eq!(
                cbm_project_lock_try_acquire(first, c"Foo".as_ptr(), &mut foo),
                OK
            );
            assert!(!foo.is_null());
            assert_eq!(
                cbm_project_lock_try_acquire(
                    second,
                    c"foo".as_ptr(),
                    &mut alias
                ),
                BUSY
            );
            assert!(alias.is_null());
            assert_eq!(
                cbm_project_lock_acquire(
                    second,
                    c"bar".as_ptr(),
                    u64::MAX,
                    ptr::null(),
                    &mut bar
                ),
                OK
            );
            assert!(!bar.is_null());
            assert_eq!(cbm_project_lock_lease_release(&mut bar), OK);
            assert_eq!(cbm_project_lock_lease_release(&mut foo), OK);

            let mut all = ptr::null_mut();
            assert_eq!(
                cbm_project_lock_acquire(
                    first,
                    c"*".as_ptr(),
                    u64::MAX,
                    ptr::null(),
                    &mut all
                ),
                OK
            );
            assert!(!all.is_null());
            assert_eq!(
                cbm_project_lock_try_acquire(
                    second,
                    c"unrelated".as_ptr(),
                    &mut bar
                ),
                BUSY
            );
            assert!(bar.is_null());
            assert_eq!(cbm_project_lock_lease_release(&mut all), OK);
            assert_eq!(cbm_project_lock_manager_free(&mut second), OK);
            assert_eq!(cbm_project_lock_manager_free(&mut first), OK);
            assert!(first.is_null() && second.is_null());
            cbm_daemon_ipc_endpoint_free(endpoint);
        }
    }
}

#[cfg(all(test, feature = "c-backend"))]
pub(crate) unsafe fn close_test_directory(directory: *mut std::ffi::c_void) {
    // SAFETY: the test transfers the directory from the IPC constructor.
    unsafe { cbm_private_lock_directory_close(directory.cast()) }
}
