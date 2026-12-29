//! Parent-death containment for native frontends and workers.

use std::ffi::{c_int, c_void};
use std::ptr;
use std::sync::atomic::Ordering;

use super::signals::SHUTDOWN;

#[repr(C)]
struct Thread {
    #[cfg(unix)]
    handle: libc::pthread_t,
    #[cfg(windows)]
    handle: *mut c_void,
}

type ThreadFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;

unsafe extern "C" {
    fn cbm_thread_create(
        thread: *mut Thread,
        stack: usize,
        f: ThreadFn,
        arg: *mut c_void,
    ) -> c_int;
    fn cbm_thread_detach(thread: *mut Thread) -> c_int;
    fn cbm_thread_join(thread: *mut Thread) -> c_int;
}

fn start(
    stack: usize,
    f: ThreadFn,
    arg: *mut c_void,
    join_on_failure: bool,
) -> bool {
    let mut thread = std::mem::MaybeUninit::<Thread>::uninit();
    // SAFETY: the thread output has the native layout, the callback is valid
    // for the lifetime of the thread, and arg is an opaque value it understands.
    unsafe {
        if cbm_thread_create(thread.as_mut_ptr(), stack, f, arg) != 0 {
            return false;
        }
        if cbm_thread_detach(thread.as_mut_ptr()) != 0 {
            if join_on_failure {
                SHUTDOWN.store(1, Ordering::SeqCst);
                cbm_thread_join(thread.as_mut_ptr());
            }
            return false;
        }
    }
    true
}

#[cfg(unix)]
mod posix {
    use super::*;
    use std::ffi::c_char;

    fn watch(initial_ppid: libc::pid_t, worker: bool) -> *mut c_void {
        while SHUTDOWN.load(Ordering::SeqCst) == 0 {
            // SAFETY: these POSIX calls have no borrowed state.
            unsafe {
                libc::usleep(500000);
                if SHUTDOWN.load(Ordering::SeqCst) != 0 {
                    break;
                }
                if initial_ppid > 1 && libc::getppid() != initial_ppid {
                    let message =
                        b"level=warn msg=parent.exited reason=ppid_changed\n";
                    crate::ffi_output::bytes(message);
                    libc::write(
                        libc::STDERR_FILENO,
                        message.as_ptr().cast(),
                        message.len(),
                    );
                    if worker {
                        libc::kill(-libc::getpid(), libc::SIGKILL);
                    }
                    libc::_exit(0);
                }
            }
        }
        ptr::null_mut()
    }

    unsafe extern "C" fn worker(arg: *mut c_void) -> *mut c_void {
        watch(arg.addr() as libc::pid_t, true)
    }

    unsafe extern "C" fn client(arg: *mut c_void) -> *mut c_void {
        watch(arg.addr() as libc::pid_t, false)
    }

    #[unsafe(no_mangle)]
    extern "C" fn cbm_rust_worker_start_parent_watchdog(
        initial_ppid: libc::pid_t,
        stack: usize,
    ) -> bool {
        start(
            stack,
            worker,
            ptr::without_provenance_mut(initial_ppid as usize),
            false,
        )
    }

    #[unsafe(no_mangle)]
    extern "C" fn cbm_rust_client_start_parent_watchdog(
        initial_ppid: libc::pid_t,
        stack: usize,
    ) -> bool {
        initial_ppid <= 1
            || start(
                stack,
                client,
                ptr::without_provenance_mut(initial_ppid as usize),
                true,
            )
    }

    #[unsafe(no_mangle)]
    extern "C" fn cbm_rust_worker_prepare_process_group() -> bool {
        // SAFETY: operate on this process only, before stateful worker work.
        unsafe {
            let pid = libc::getpid();
            (libc::setpgid(0, 0) == 0 || libc::getpgrp() == pid)
                && libc::getpgrp() == pid
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_worker_containment_unavailable(
        why: *const c_char,
    ) -> ! {
        let why = if why.is_null() {
            c"unspecified".as_ptr()
        } else {
            why
        };
        let mut message = [0u8; 256];
        // SAFETY: the failure detail is a readable C string and the local
        // output buffer is writable. Raw output and _exit avoid stdio locks.
        unsafe {
            let n = libc::snprintf(message.as_mut_ptr().cast(), message.len(), c"CBM index worker could not start: process-tree containment unavailable (%s; pid=%ld pgrp=%ld ppid=%ld)\n".as_ptr(), why, libc::getpid() as libc::c_long, libc::getpgrp() as libc::c_long, libc::getppid() as libc::c_long);
            if n > 0 {
                libc::write(
                    libc::STDERR_FILENO,
                    message.as_ptr().cast(),
                    (n as usize).min(message.len() - 1),
                );
            }
            libc::kill(-libc::getpid(), libc::SIGKILL);
            libc::_exit(1);
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use windows_sys::Win32::Foundation::{
        CloseHandle, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcessId, OpenProcess, PROCESS_SYNCHRONIZE,
        WaitForSingleObject,
    };

    #[repr(C)]
    struct ProcessEntry {
        size: u32,
        usage: u32,
        pid: u32,
        heap_id: usize,
        module_id: u32,
        threads: u32,
        parent_pid: u32,
        base_priority: i32,
        flags: u32,
        exe_file: [u16; 260],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
        fn Process32FirstW(
            snapshot: *mut c_void,
            entry: *mut ProcessEntry,
        ) -> c_int;
        fn Process32NextW(
            snapshot: *mut c_void,
            entry: *mut ProcessEntry,
        ) -> c_int;
    }

    unsafe extern "C" {
        fn cbm_entry_stderr() -> *mut libc::FILE;
    }

    #[unsafe(no_mangle)]
    extern "C" fn cbm_rust_win_parent_pid_from_snapshot() -> u32 {
        // SAFETY: the Toolhelp API initializes the local process entry record.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(2, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return 0;
            }
            let mut entry: ProcessEntry = std::mem::zeroed();
            entry.size = std::mem::size_of::<ProcessEntry>() as u32;
            let self_pid = GetCurrentProcessId();
            let mut available = Process32FirstW(snapshot, &mut entry) != 0;
            let mut parent_pid = 0;
            while available {
                if entry.pid == self_pid {
                    parent_pid = entry.parent_pid;
                    break;
                }
                available = Process32NextW(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
            parent_pid
        }
    }

    unsafe extern "C" fn client(parent: *mut c_void) -> *mut c_void {
        while SHUTDOWN.load(Ordering::SeqCst) == 0 {
            // SAFETY: start holds this process handle open for the lifetime of the watcher.
            unsafe {
                let status = WaitForSingleObject(parent, 500);
                if status == WAIT_OBJECT_0 {
                    let message =
                        b"level=warn msg=parent.exited reason=handle_signaled\n";
                    libc::write(
                        libc::fileno(cbm_entry_stderr()),
                        message.as_ptr().cast(),
                        message.len() as u32,
                    );
                    libc::_exit(0);
                }
                if status != WAIT_TIMEOUT {
                    break;
                }
            }
        }
        ptr::null_mut()
    }

    #[unsafe(no_mangle)]
    extern "C" fn cbm_rust_client_start_parent_watchdog(
        initial_ppid: u32,
        stack: usize,
    ) -> bool {
        if initial_ppid == 0 {
            return true;
        }
        // SAFETY: the handle is held for process lifetime on success and closed on failure.
        unsafe {
            let parent = OpenProcess(PROCESS_SYNCHRONIZE, 0, initial_ppid);
            if parent.is_null() {
                return true;
            }
            if !start(stack, client, parent, true) {
                CloseHandle(parent);
                return false;
            }
        }
        true
    }
}
