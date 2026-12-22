//! Watches for install, update or uninstall while a client does local work,
//! and ends the process if that work does not stop in time.

use std::ffi::{CStr, c_char, c_int};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use super::session::{CancelFn, Native};
use crate::native_thread::NativeThread;

/// Each probe tries to take the maintenance lock. At 10 ms this used about
/// 20% of a core in every MCP session. An activation waits 15 s for clients,
/// so finding it 250 ms late still leaves room for the 3 s grace period.
const IDLE_POLL: Duration = Duration::from_millis(250);
const GRACE_POLL: Duration = Duration::from_millis(10);
/// The owner may be stopping a supervised process tree. Allow the whole
/// graceful and forced window (CBM_SUBPROCESS_MAX_CANCEL_GRACE_MS and
/// CBM_SUBPROCESS_FORCE_SETTLE_MS), and one more second.
const GRACE: Duration =
    Duration::from_millis(MAX_CANCEL_GRACE_MS + FORCE_SETTLE_MS + 1000);
const MAX_CANCEL_GRACE_MS: u64 = 1000;
const FORCE_SETTLE_MS: u64 = 1000;
const PARTICIPANT_NAME_CAP: usize = 64;

// cbm_version_cohort_maintenance_presence_t
const MAINTENANCE_ABSENT: c_int = 0;
const MAINTENANCE_REQUESTED: c_int = 1;

unsafe extern "C" {
    fn cbm_version_cohort_maintenance_presence_terminal(
        manager: Native,
    ) -> c_int;
}

/// Everything the observer thread reads.
struct Watch {
    manager: Native,
    cancel: Option<CancelFn>,
    context: Native,
    exit_when_cancel_not_needed: bool,
    exit_code: c_int,
    stopping: AtomicBool,
}

pub(super) struct Monitor {
    thread: NativeThread,
    // The observer borrows the box until it is joined.
    watch: Box<Watch>,
}

impl Watch {
    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    fn exit(&self, code: c_int) -> ! {
        // SAFETY: Immediate exit lets the system release locks. It must not
        // flush stdio, which another thread may hold while blocked on a pipe.
        unsafe { libc::_exit(code) }
    }

    /// This thread must stay runnable when every other one is blocked on a
    /// full pipe, so it never logs or writes to the agent's streams. The
    /// activation keeps its own durable record.
    fn run(&self) {
        while !self.stopping() {
            #[cfg(feature = "native-engine-test-seams")]
            super::test_seams::observe();
            let presence = unsafe {
                cbm_version_cohort_maintenance_presence_terminal(self.manager)
            };
            match presence {
                MAINTENANCE_ABSENT => {
                    #[cfg(feature = "native-engine-test-seams")]
                    super::test_seams::note_idle_sleep(IDLE_POLL);
                    sleep(IDLE_POLL);
                }
                MAINTENANCE_REQUESTED => return self.wind_down(),
                // Without proof of absence, local work must not continue into
                // a binary replacement.
                _ => self.exit(libc::EXIT_FAILURE),
            }
        }
    }

    fn wind_down(&self) {
        let cancelled = self
            .cancel
            // SAFETY: The owner keeps the callback context alive until stop.
            .is_some_and(|cancel| unsafe { cancel(self.context) });
        if self.exit_when_cancel_not_needed && !cancelled {
            self.exit(self.exit_code);
        }
        let deadline = Instant::now() + GRACE;
        while !self.stopping() && Instant::now() < deadline {
            sleep(GRACE_POLL);
        }
        if !self.stopping() {
            self.exit(self.exit_code);
        }
    }
}

unsafe extern "C" fn observe(watch: Native) -> Native {
    // SAFETY: Monitor keeps the watch alive until this thread is joined.
    unsafe { &*watch.cast::<Watch>() }.run();
    null_mut()
}

impl Monitor {
    /// # Safety
    /// `manager` and `context` must stay valid until the monitor stops.
    pub(super) unsafe fn start(
        manager: Native,
        cancel: Option<CancelFn>,
        context: Native,
        exit_code: c_int,
        exit_when_cancel_not_needed: bool,
    ) -> Option<Self> {
        let watch = Box::new(Watch {
            manager,
            cancel,
            context,
            exit_when_cancel_not_needed,
            exit_code,
            stopping: AtomicBool::new(false),
        });
        let shared = (&raw const *watch).cast_mut().cast();
        // SAFETY: The box keeps its address, and stop joins the thread.
        let thread = unsafe { NativeThread::start(observe, shared) }.ok()?;
        Some(Self { thread, watch })
    }

    /// False means that the observer may still run, so the caller must exit
    /// the process instead of freeing what it borrows.
    pub(super) fn stop(&mut self) -> bool {
        self.watch.stopping.store(true, Ordering::Release);
        self.thread.join()
    }
}

/// Watch over a one-shot command or a supervised worker.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_maintenance_monitor_start(
    manager: Native,
    cancel: Option<CancelFn>,
    context: Native,
    exit_code: c_int,
    participant: *const c_char,
) -> *mut Monitor {
    if manager.is_null() || exit_code < 0 || participant.is_null() {
        return null_mut();
    }
    // SAFETY: C lends the name for the call, and the manager and context
    // until stop.
    let name = unsafe { CStr::from_ptr(participant) }.count_bytes();
    if !(1..PARTICIPANT_NAME_CAP).contains(&name) {
        return null_mut();
    }
    unsafe { Monitor::start(manager, cancel, context, exit_code, false) }
        .map_or(null_mut(), |monitor| Box::into_raw(Box::new(monitor)))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_maintenance_monitor_stop(
    monitor_io: *mut *mut Monitor,
) -> bool {
    // SAFETY: C passes the slot that holds the pointer from start.
    unsafe {
        let Some(slot) = monitor_io.as_mut() else {
            return false;
        };
        if !slot.as_mut().is_some_and(Monitor::stop) {
            return false;
        }
        drop(Box::from_raw(*slot));
        *slot = null_mut();
    }
    true
}
