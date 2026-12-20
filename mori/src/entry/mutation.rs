//! Native project mutation leases and maintenance cancellation callbacks.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::Write;
use std::ptr;

use super::ffi::Stream;

type Handle = *mut c_void;

#[repr(C)]
struct Lease {
    project: *mut c_char,
    handle: Handle,
    next: *mut Lease,
}

// main.c's worker lease probe reads this layout.
#[repr(C)]
pub(crate) struct Mutation {
    manager: Handle,
    leases: *mut Lease,
    feedback: *mut libc::FILE,
    index_worker: bool,
    waiting_reported: bool,
}

impl Mutation {
    pub(crate) fn new(
        manager: Handle,
        feedback: *mut libc::FILE,
        index_worker: bool,
    ) -> Self {
        Self {
            manager,
            leases: ptr::null_mut(),
            feedback,
            index_worker,
            waiting_reported: false,
        }
    }
}

#[cfg(unix)]
type NativeMutex = libc::pthread_mutex_t;
#[cfg(windows)]
#[repr(C)]
struct NativeMutex {
    debug_info: *mut c_void,
    lock_count: i32,
    recursion_count: i32,
    owning_thread: Handle,
    semaphore: Handle,
    spin_count: usize,
}

#[repr(C)]
struct Maintenance {
    mutex: NativeMutex,
    server: Handle,
    cancelled: bool,
}

unsafe extern "C" {
    fn cbm_entry_alloc(size: usize) -> Handle;
    fn cbm_entry_free(memory: Handle);
    fn cbm_project_lock_acquire(
        manager: Handle,
        project: *const c_char,
        deadline: u64,
        cancel: *const c_void,
        lease: *mut Handle,
    ) -> c_int;
    fn cbm_project_lock_try_acquire(
        manager: Handle,
        project: *const c_char,
        lease: *mut Handle,
    ) -> c_int;
    fn cbm_rust_project_lock_release_fully(lease: *mut Handle);
    fn cbm_rust_main_deadline_after(timeout: u32) -> u64;
    fn cbm_entry_worker_project_lock_marker(mutation: *const Mutation) -> bool;
    fn cbm_log(level: c_int, message: *const c_char, ...);
    fn cbm_mutex_init(mutex: *mut NativeMutex);
    fn cbm_mutex_lock(mutex: *mut NativeMutex);
    fn cbm_mutex_unlock(mutex: *mut NativeMutex);
    fn cbm_mutex_destroy(mutex: *mut NativeMutex);
    fn cbm_mcp_server_cancel_active(server: Handle) -> bool;
    fn cbm_mcp_server_set_project_mutation_guard(
        server: Handle,
        begin: unsafe extern "C" fn(Handle, *const c_char) -> bool,
        end: unsafe extern "C" fn(Handle, *const c_char),
        context: Handle,
    );
    fn cbm_mcp_server_set_project_mutation_try_guard(
        server: Handle,
        try_begin: unsafe extern "C" fn(Handle, *const c_char) -> bool,
    );
    fn cbm_daemon_maintenance_monitor_stop(monitor: *mut Handle) -> bool;
    fn cbm_config_cli_output(error: bool, data: *const u8, len: usize) -> usize;
    fn cbm_config_cli_flush(error: bool) -> c_int;
}

unsafe fn mutation_begin(
    context: Handle,
    project: *const c_char,
    wait: bool,
) -> bool {
    // SAFETY: native caller supplies the live mutation context or NULL.
    let Some(mutation) = (unsafe { context.cast::<Mutation>().as_mut() }) else {
        return false;
    };
    // SAFETY: non-null project points to the original NUL-terminated project name.
    if mutation.manager.is_null()
        || project.is_null()
        || unsafe { *project == 0 }
    {
        return false;
    }
    // SAFETY: the native lock manager and mutation remain live; allocated
    // lease nodes and project strings are owned by this mutation until release.
    unsafe {
        loop {
            let mut lease = ptr::null_mut();
            let status = if wait {
                cbm_project_lock_acquire(
                    mutation.manager,
                    project,
                    cbm_rust_main_deadline_after(100),
                    ptr::null(),
                    &mut lease,
                )
            } else {
                cbm_project_lock_try_acquire(
                    mutation.manager,
                    project,
                    &mut lease,
                )
            };
            if status == 0 && !lease.is_null() {
                let held = cbm_entry_alloc(std::mem::size_of::<Lease>())
                    .cast::<Lease>();
                if held.is_null() {
                    cbm_rust_project_lock_release_fully(&mut lease);
                    return false;
                }
                let name = CStr::from_ptr(project).to_bytes_with_nul();
                let copy = cbm_entry_alloc(name.len()).cast::<c_char>();
                if copy.is_null() {
                    cbm_entry_free(held.cast());
                    cbm_rust_project_lock_release_fully(&mut lease);
                    return false;
                }
                ptr::copy_nonoverlapping(name.as_ptr().cast(), copy, name.len());
                crate::ffi_output::written(copy, name.len());
                held.write(Lease {
                    project: copy,
                    handle: lease,
                    next: mutation.leases,
                });
                mutation.leases = held;
                if !cbm_entry_worker_project_lock_marker(mutation) {
                    mutation.leases = (*held).next;
                    cbm_rust_project_lock_release_fully(&mut (*held).handle);
                    cbm_entry_free(copy.cast());
                    cbm_entry_free(held.cast());
                    return false;
                }
                return true;
            }
            cbm_rust_project_lock_release_fully(&mut lease);
            if status != 1 {
                cbm_log(
                    3,
                    c"cli.project_lock_failed".as_ptr(),
                    c"project".as_ptr(),
                    project,
                    c"action".as_ptr(),
                    c"refuse_mutation".as_ptr(),
                    ptr::null::<c_char>(),
                );
                return false;
            }
            if !wait {
                return false;
            }
            if !mutation.feedback.is_null() && !mutation.waiting_reported {
                let mut feedback = Stream(mutation.feedback);
                let _ =
                    feedback.write_all(b"Waiting for another CBM mutation of ");
                let _ = feedback.write_all(CStr::from_ptr(project).to_bytes());
                let _ = feedback.write_all(b"...\n");
                let _ = feedback.flush();
                mutation.waiting_reported = true;
            }
        }
    }
}

unsafe extern "C" fn cbm_rust_local_cli_mutation_begin(
    context: Handle,
    project: *const c_char,
) -> bool {
    // SAFETY: forwarded native mutation and project contracts.
    unsafe { mutation_begin(context, project, true) }
}

unsafe extern "C" fn cbm_rust_local_cli_mutation_try_begin(
    context: Handle,
    project: *const c_char,
) -> bool {
    // SAFETY: forwarded native mutation and project contracts.
    unsafe { mutation_begin(context, project, false) }
}

unsafe fn release(held: *mut Lease) {
    // SAFETY: caller removed this owned lease node from its list.
    unsafe {
        cbm_rust_project_lock_release_fully(&mut (*held).handle);
        cbm_entry_free((*held).project.cast());
        cbm_entry_free(held.cast());
    }
}

unsafe extern "C" fn cbm_rust_local_cli_mutation_end(
    context: Handle,
    project: *const c_char,
) {
    if context.is_null() || project.is_null() {
        return;
    }
    // SAFETY: native mutation owns its linked list; project is a live C string.
    unsafe {
        let mutation = &mut *context.cast::<Mutation>();
        let project = CStr::from_ptr(project);
        let mut cursor = &mut mutation.leases;
        while !(*cursor).is_null()
            && CStr::from_ptr((**cursor).project) != project
        {
            cursor = &mut (**cursor).next;
        }
        let held = *cursor;
        if !held.is_null() {
            *cursor = (*held).next;
            release(held);
        }
    }
}

/// Makes `server` take project leases through `mutation` while it writes.
pub(crate) unsafe fn guard(server: Handle, mutation: *mut Mutation) {
    // SAFETY: the caller keeps the server and mutation live until release_all.
    unsafe {
        cbm_mcp_server_set_project_mutation_guard(
            server,
            cbm_rust_local_cli_mutation_begin,
            cbm_rust_local_cli_mutation_end,
            mutation.cast(),
        );
        cbm_mcp_server_set_project_mutation_try_guard(
            server,
            cbm_rust_local_cli_mutation_try_begin,
        );
    }
}

pub(crate) unsafe fn release_all(mutation: *mut Mutation) {
    // SAFETY: native caller supplies a live mutation or NULL.
    let Some(mutation) = (unsafe { mutation.as_mut() }) else {
        return;
    };
    while !mutation.leases.is_null() {
        let held = mutation.leases;
        // SAFETY: the mutation owns the linked-list head.
        unsafe {
            mutation.leases = (*held).next;
            release(held);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_entry_local_maintenance_context_init(
    context: *mut Maintenance,
) {
    // SAFETY: native caller supplies writable uninitialized context storage.
    unsafe {
        ptr::write_bytes(context, 0, 1);
        crate::ffi_output::written(context, 1);
        cbm_mutex_init(ptr::addr_of_mut!((*context).mutex));
    }
}

pub(crate) unsafe fn maintenance_bind(context: Handle, server: Handle) {
    let context = context.cast::<Maintenance>();
    if context.is_null() {
        return;
    }
    // SAFETY: the context is initialized and remains live until its monitor joins.
    unsafe {
        let mutex = ptr::addr_of_mut!((*context).mutex);
        cbm_mutex_lock(mutex);
        (*context).server = server;
        cbm_mutex_unlock(mutex);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_entry_local_command_cancel(context: Handle) -> bool {
    let context = context.cast::<Maintenance>();
    if context.is_null() {
        return false;
    }
    // SAFETY: mutex serializes server access with command teardown.
    unsafe {
        let mutex = ptr::addr_of_mut!((*context).mutex);
        cbm_mutex_lock(mutex);
        let server = (*context).server;
        let cancelled =
            !server.is_null() && cbm_mcp_server_cancel_active(server);
        (*context).cancelled |= cancelled;
        cbm_mutex_unlock(mutex);
        cancelled
    }
}

pub(crate) unsafe fn maintenance_cancelled(context: Handle) -> bool {
    let context = context.cast::<Maintenance>();
    if context.is_null() {
        return false;
    }
    // SAFETY: the native context is live and mutex serializes observer state.
    unsafe {
        let mutex = ptr::addr_of_mut!((*context).mutex);
        cbm_mutex_lock(mutex);
        let cancelled = (*context).cancelled;
        cbm_mutex_unlock(mutex);
        cancelled
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_entry_local_maintenance_finish(
    monitor: *mut Handle,
    context: *mut Maintenance,
    initialized: bool,
    participant: *const c_char,
) {
    // SAFETY: native caller supplies its owned monitor slot and maintenance context.
    unsafe {
        if !monitor.is_null()
            && !(*monitor).is_null()
            && !cbm_daemon_maintenance_monitor_stop(monitor)
        {
            cbm_log(
                3,
                c"participant.maintenance_join_failed".as_ptr(),
                c"participant".as_ptr(),
                participant,
                c"action".as_ptr(),
                c"process_exit".as_ptr(),
                ptr::null::<c_char>(),
            );
            cbm_config_cli_flush(false);
            cbm_config_cli_flush(true);
            libc::_exit(1);
        }
        if initialized {
            cbm_mutex_destroy(ptr::addr_of_mut!((*context).mutex));
            ptr::write_bytes(context, 0, 1);
            crate::ffi_output::written(context, 1);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_entry_coordination_cleanup_fail_stop(
    component: *const c_char,
) -> ! {
    // SAFETY: native cleanup component is a live C string or NULL; the process
    // must exit without unwinding while native claims remain held.
    unsafe {
        cbm_log(
            3,
            c"coordination.cleanup_timeout".as_ptr(),
            c"component".as_ptr(),
            component,
            c"action".as_ptr(),
            c"process_exit".as_ptr(),
            ptr::null::<c_char>(),
        );
        let component = if component.is_null() {
            c"unknown"
        } else {
            CStr::from_ptr(component)
        };
        for bytes in [
            b"mori: coordination cleanup timed out (".as_slice(),
            component.to_bytes(),
            b"); terminating so the OS releases retained claims\n",
        ] {
            crate::ffi_output::bytes(bytes);
            cbm_config_cli_output(true, bytes.as_ptr(), bytes.len());
        }
        cbm_config_cli_flush(false);
        cbm_config_cli_flush(true);
        libc::_exit(1);
    }
}
