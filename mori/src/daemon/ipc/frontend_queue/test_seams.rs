//! Counters and controls for the C suite. Production builds have none.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::thread::sleep;
use std::time::Duration;

static HOLD_MONITOR: AtomicBool = AtomicBool::new(false);
static MONITOR_WAITING: AtomicBool = AtomicBool::new(false);
static MONITOR_OBSERVATIONS: AtomicU64 = AtomicU64::new(0);
static MONITOR_IDLE_SLEEP_MS: AtomicU32 = AtomicU32::new(0);
static WORKER_IDLE_CYCLES: AtomicU64 = AtomicU64::new(0);
static ROUTED_CANCELLATIONS: AtomicU64 = AtomicU64::new(0);
static REPLAY_TIMEOUT_MS: AtomicU32 = AtomicU32::new(0);

pub(super) fn observe() {
    MONITOR_OBSERVATIONS.fetch_add(1, SeqCst);
    if HOLD_MONITOR.load(SeqCst) {
        MONITOR_WAITING.store(true, SeqCst);
        while HOLD_MONITOR.load(SeqCst) {
            sleep(Duration::from_millis(1));
        }
        MONITOR_WAITING.store(false, SeqCst);
    }
}

pub(super) fn note_idle_sleep(duration: Duration) {
    MONITOR_IDLE_SLEEP_MS.store(duration.as_millis() as u32, SeqCst);
}

pub(super) fn note_worker_idle() {
    WORKER_IDLE_CYCLES.fetch_add(1, SeqCst);
}

pub(super) fn note_cancellation() {
    ROUTED_CANCELLATIONS.fetch_add(1, SeqCst);
}

pub(super) fn note_replay(timeout_ms: u32) {
    REPLAY_TIMEOUT_MS.store(timeout_ms, SeqCst);
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_frontend_test_observer_reset(hold_monitor: bool) {
    MONITOR_OBSERVATIONS.store(0, SeqCst);
    MONITOR_IDLE_SLEEP_MS.store(0, SeqCst);
    WORKER_IDLE_CYCLES.store(0, SeqCst);
    MONITOR_WAITING.store(false, SeqCst);
    HOLD_MONITOR.store(hold_monitor, SeqCst);
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_frontend_test_observer_release() {
    HOLD_MONITOR.store(false, SeqCst);
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_frontend_test_monitor_waiting() -> bool {
    MONITOR_WAITING.load(SeqCst)
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_frontend_test_monitor_observations() -> u64 {
    MONITOR_OBSERVATIONS.load(SeqCst)
}

/// The worker never probes for maintenance itself.
#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_frontend_test_worker_observations() -> u64 {
    0
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_frontend_test_worker_idle_cycles() -> u64 {
    WORKER_IDLE_CYCLES.load(SeqCst)
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_frontend_test_routed_cancellations() -> u64 {
    ROUTED_CANCELLATIONS.load(SeqCst)
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_frontend_test_replay_timeout_ms() -> u32 {
    REPLAY_TIMEOUT_MS.load(SeqCst)
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_frontend_test_monitor_idle_sleep_ms() -> u32 {
    MONITOR_IDLE_SLEEP_MS.load(SeqCst)
}
