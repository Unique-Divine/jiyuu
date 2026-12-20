//! Process I/O for the hook augmenter: the hard deadline, the standard
//! streams and the platform path calls.
//!
//! C frees the strings this module hands out and reads the output through C
//! stdio, so allocation and output go through the C runtime.

use std::ffi::{c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};

use super::STDIN_CAP;

pub(super) fn alloc(size: usize) -> *mut c_char {
    // SAFETY: malloc accepts any size and may return null.
    unsafe { libc::malloc(size) }.cast()
}

/// The pointer must be null or a live allocation from `alloc` or C `malloc`.
pub(super) unsafe fn free(ptr: *mut c_void) {
    // SAFETY: guaranteed by the caller.
    unsafe { libc::free(ptr) }
}

/// The pointer must be a live NUL-terminated string.
pub(super) unsafe fn write(output: *const c_char) {
    // C stdio keeps the output in order with what C prints and flushes it
    // when the process exits.
    // SAFETY: the format takes one string, which the caller guarantees.
    unsafe { libc::printf(c"%s".as_ptr(), output) };
}

/// The buffer must hold `cap` bytes.
pub(super) unsafe fn getcwd(buffer: *mut c_char, cap: usize) -> bool {
    // SAFETY: guaranteed by the caller.
    !unsafe { libc::getcwd(buffer, cap as _) }.is_null()
}

/// `input` must be a NUL-terminated string. The buffer must hold `cap` bytes
/// and, on POSIX, at least `PATH_MAX`.
pub(super) unsafe fn fs_resolve(
    input: *const c_char,
    buffer: *mut c_char,
    cap: usize,
) -> bool {
    #[cfg(windows)]
    {
        unsafe extern "C" {
            fn _fullpath(
                buffer: *mut c_char,
                input: *const c_char,
                cap: usize,
            ) -> *mut c_char;
        }
        // SAFETY: guaranteed by the caller.
        !unsafe { _fullpath(buffer, input, cap) }.is_null()
    }
    #[cfg(not(windows))]
    {
        let _ = cap;
        // SAFETY: guaranteed by the caller.
        !unsafe { libc::realpath(input, buffer) }.is_null()
    }
}

// main() reads stdin early on the hook-client path so the no-op gate can run
// before executable-identity hashing. It hands the bytes back here so every
// later reader sees them exactly once.
static PREFETCHED: AtomicPtr<c_char> = AtomicPtr::new(ptr::null_mut());

/// `owned` must be null or a NUL-terminated `malloc` allocation, which this
/// module then owns.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_hook_augment_prefetch_stdin(owned: *mut c_char) {
    let previous = PREFETCHED.swap(owned, Ordering::Relaxed);
    // SAFETY: the previous value is null or an allocation this module owns.
    unsafe { libc::free(previous.cast()) };
}

/// Read at most `STDIN_CAP` bytes of stdin into a `malloc` string that the
/// caller frees. Null when the allocation fails.
#[unsafe(no_mangle)]
pub(super) extern "C" fn cbm_hook_augment_read_stdin() -> *mut c_char {
    let prefetched = PREFETCHED.swap(ptr::null_mut(), Ordering::Relaxed);
    if !prefetched.is_null() {
        return prefetched;
    }
    // SAFETY: malloc accepts any size and may return null.
    let buffer = unsafe { libc::malloc(STDIN_CAP + 1) }.cast::<u8>();
    if buffer.is_null() {
        return ptr::null_mut();
    }
    let mut total = 0;
    while total < STDIN_CAP {
        // SAFETY: the buffer has STDIN_CAP - total bytes left after `total`.
        let count = unsafe {
            libc::read(0, buffer.add(total).cast(), (STDIN_CAP - total) as _)
        };
        if count <= 0 {
            break;
        }
        total += count as usize;
    }
    // SAFETY: total <= STDIN_CAP and the buffer holds STDIN_CAP + 1 bytes.
    unsafe { *buffer.add(total) = 0 };
    buffer.cast()
}

// A slow SQLite open or query must never stall the agent. When the timer
// fires the process exits 0 at once. Output is written exactly once at the
// very end, so firing mid-work yields a clean no-op, never partial JSON.
//
// A fired deadline would otherwise look like "no matches", so the handler
// first writes a breadcrumb to <cache_dir>/logs/hook-augment-timeouts.log and
// to stderr. The file and the message are prepared when the deadline is
// armed, since the handler may only call async-signal-safe functions.
#[cfg(unix)]
mod deadline {
    use std::ffi::{CStr, CString, c_char, c_int, c_uint};
    use std::os::unix::ffi::OsStrExt;
    use std::ptr;
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

    const PATH_CAP: usize = 1024;
    const CRUMB_CAP: usize = 160;
    /// `CBM_MKDIR_FOLLOW_OWNED`: follow a symlink the invoking user owns.
    const MKDIR_FOLLOW_OWNED: c_uint = 1;

    static CRUMB_FD: AtomicI32 = AtomicI32::new(-1);
    static CRUMB_LEN: AtomicUsize = AtomicUsize::new(0);
    static mut CRUMB: [u8; CRUMB_CAP] = [0; CRUMB_CAP];

    unsafe extern "C" {
        fn cbm_resolve_cache_dir() -> *const c_char;
        fn cbm_mkdir_p_ex(
            path: *const c_char,
            mode: c_int,
            policy: c_uint,
        ) -> bool;
    }

    extern "C" fn exit_on_deadline(_signal: c_int) {
        let len = CRUMB_LEN.load(Ordering::Relaxed);
        if len > 0 {
            let message = (&raw const CRUMB).cast();
            let fd = CRUMB_FD.load(Ordering::Relaxed);
            // SAFETY: write and _exit are async-signal-safe, and the first
            // `len` bytes of CRUMB were written before the length was stored.
            unsafe {
                if fd >= 0 {
                    libc::write(fd, message, len);
                }
                libc::write(libc::STDERR_FILENO, message, len);
            }
        }
        // SAFETY: _exit is async-signal-safe.
        unsafe { libc::_exit(0) }
    }

    /// The timeout log path. `None` when it does not fit `PATH_CAP`: a path
    /// cut off there would name some other file, and `O_CREAT` would create
    /// it. Then there is no breadcrumb file and the hook runs on.
    fn crumb_log_path() -> Option<CString> {
        let fits = |path: Vec<u8>| (path.len() < PATH_CAP).then_some(path);
        let override_path = std::env::var_os("CBM_HOOK_TIMEOUT_LOG")
            .filter(|path| !path.is_empty());
        let path = if let Some(path) = override_path {
            fits(path.as_bytes().to_vec())?
        } else {
            // <cache_dir>/logs is where every component logs.
            // SAFETY: the call takes no arguments.
            let cache = unsafe { cbm_resolve_cache_dir() };
            if cache.is_null() {
                return None;
            }
            // SAFETY: a non-null result is a NUL-terminated string.
            let cache = unsafe { CStr::from_ptr(cache) }.to_bytes();
            let dir = fits([cache, b"/logs"].concat())?;
            let path = fits([&dir[..], b"/hook-augment-timeouts.log"].concat())?;
            let dir = CString::new(dir).ok()?;
            // SAFETY: dir is a NUL-terminated string.
            unsafe { cbm_mkdir_p_ex(dir.as_ptr(), 0o755, MKDIR_FOLLOW_OWNED) };
            path
        };
        CString::new(path).ok()
    }

    fn open_crumb_log(deadline_ms: c_int) {
        // Format the breadcrumb before the log path is resolved, so stderr
        // still gets the line when the file cannot be opened.
        let message = format!(
            "hook-augment: deadline_exceeded ms={deadline_ms} pid={} (raise \
             via CBM_HOOK_DEADLINE_MS)\n",
            std::process::id()
        );
        let len = if message.len() < CRUMB_CAP {
            // SAFETY: the message fits CRUMB. The handler reads CRUMB only
            // up to CRUMB_LEN, which is stored after the copy.
            unsafe {
                ptr::copy_nonoverlapping(
                    message.as_ptr(),
                    (&raw mut CRUMB).cast(),
                    message.len(),
                );
            }
            message.len()
        } else {
            0
        };
        CRUMB_LEN.store(len, Ordering::Relaxed);

        // Startup may arm again after resolving saved settings. Keep the
        // first descriptor; the text above is refreshed on every arm.
        if CRUMB_FD.load(Ordering::Relaxed) >= 0 {
            return;
        }
        let Some(path) = crumb_log_path() else {
            return;
        };
        // SAFETY: path is a NUL-terminated string.
        let fd = unsafe {
            libc::open(
                path.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND,
                0o644 as c_uint,
            )
        };
        CRUMB_FD.store(fd, Ordering::Relaxed);
    }

    #[unsafe(no_mangle)]
    pub(in super::super) extern "C" fn cbm_hook_augment_arm_deadline() {
        let ms = super::super::deadline_ms();
        open_crumb_log(ms);

        // SAFETY: both structs are plain data for which zero is valid, and
        // the handler only calls async-signal-safe functions.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction =
                exit_on_deadline as extern "C" fn(c_int) as libc::sighandler_t;
            libc::sigaction(libc::SIGALRM, &action, ptr::null_mut());

            let mut timer: libc::itimerval = std::mem::zeroed();
            timer.it_value.tv_sec = (ms / 1000) as _;
            timer.it_value.tv_usec = ((ms % 1000) * 1000) as _;
            libc::setitimer(libc::ITIMER_REAL, &timer, ptr::null_mut());
        }
    }

    #[unsafe(no_mangle)]
    extern "C" fn cbm_hook_augment_deadline_ms_for_testing() -> c_int {
        super::super::deadline_ms()
    }
}

#[cfg(windows)]
mod deadline {
    use std::ffi::c_void;
    use std::ptr;

    use windows_sys::Win32::System::Threading::{
        CreateTimerQueueTimer, ExitProcess, WT_EXECUTEONLYONCE,
    };

    const DEADLINE_MS: u32 = 300;

    unsafe extern "system" fn exit_on_deadline(
        _context: *mut c_void,
        _fired: bool,
    ) {
        // SAFETY: ExitProcess takes any exit code.
        unsafe { ExitProcess(0) }
    }

    #[unsafe(no_mangle)]
    pub(in super::super) extern "C" fn cbm_hook_augment_arm_deadline() {
        let mut timer = ptr::null_mut();
        // SAFETY: the timer handle is a live out-pointer and the callback
        // takes no context.
        unsafe {
            CreateTimerQueueTimer(
                &mut timer,
                ptr::null_mut(),
                Some(exit_on_deadline),
                ptr::null(),
                DEADLINE_MS,
                0,
                WT_EXECUTEONLYONCE,
            );
        }
    }
}

pub(super) use deadline::cbm_hook_augment_arm_deadline as arm_deadline;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prefetched_input_is_returned_once() {
        let owned = alloc(3);
        // SAFETY: the allocation holds three bytes and is handed over whole.
        unsafe {
            ptr::copy_nonoverlapping(c"{}".as_ptr(), owned, 3);
            cbm_hook_augment_prefetch_stdin(owned);
        }
        assert_eq!(cbm_hook_augment_read_stdin(), owned);
        assert!(PREFETCHED.load(Ordering::Relaxed).is_null());
        // SAFETY: the read handed the allocation back.
        unsafe { free(owned.cast()) };
    }

    #[test]
    fn paths_resolve_through_the_platform() {
        let mut cwd = [0; 4096];
        let mut resolved = [0; 4096];
        // SAFETY: both buffers hold 4096 bytes and the input is a C string.
        unsafe {
            assert!(getcwd(cwd.as_mut_ptr(), cwd.len()));
            assert!(fs_resolve(c".".as_ptr(), resolved.as_mut_ptr(), 4096));
            assert!(
                !fs_resolve(
                    c"/no/such/mori/path".as_ptr(),
                    resolved.as_mut_ptr(),
                    4096
                ) || cfg!(windows)
            );
        }
    }
}
