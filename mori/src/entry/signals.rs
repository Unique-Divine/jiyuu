//! Signal handling shared by the daemon host and native frontends.

use std::sync::atomic::{AtomicI32, Ordering};

// C's daemon host receives an atomic_int pointer. AtomicI32 and C int have
// the same size and alignment on the supported native targets.
#[unsafe(export_name = "cbm_rust_shutdown")]
pub(super) static SHUTDOWN: AtomicI32 = AtomicI32::new(0);

#[cfg(windows)]
unsafe extern "C" {
    fn cbm_entry_stdin() -> *mut libc::FILE;
}

#[unsafe(no_mangle)]
extern "C" fn cbm_rust_request_shutdown() {
    if SHUTDOWN.swap(1, Ordering::SeqCst) != 0 {
        return;
    }
    // SAFETY: closing stdin unblocks the reader; no allocation or locking
    // takes place in the POSIX signal handler.
    unsafe {
        #[cfg(unix)]
        libc::close(libc::STDIN_FILENO);
        #[cfg(windows)]
        libc::close(libc::fileno(cbm_entry_stdin()));
    }
}

extern "C" fn signal_handler(_: libc::c_int) {
    cbm_rust_request_shutdown();
}

#[unsafe(no_mangle)]
extern "C" fn cbm_rust_setup_signal_handlers() {
    // SAFETY: the native entry installs handlers before starting threads.
    unsafe {
        #[cfg(unix)]
        {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction =
                signal_handler as *const () as libc::sighandler_t;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut());
            libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
        }
        #[cfg(windows)]
        {
            libc::signal(
                libc::SIGTERM,
                signal_handler as *const () as libc::sighandler_t,
            );
            libc::signal(
                libc::SIGINT,
                signal_handler as *const () as libc::sighandler_t,
            );
        }
    }
}
