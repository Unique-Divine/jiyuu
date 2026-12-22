//! Counters for the C suite. Production builds have none.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};

static ROUTED_CANCELLATIONS: AtomicU64 = AtomicU64::new(0);
static REPLAY_TIMEOUT_MS: AtomicU32 = AtomicU32::new(0);

pub(super) fn note_cancellation() {
    ROUTED_CANCELLATIONS.fetch_add(1, SeqCst);
}

pub(super) fn note_replay(timeout_ms: u32) {
    REPLAY_TIMEOUT_MS.store(timeout_ms, SeqCst);
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_frontend_test_routed_cancellations() -> u64 {
    ROUTED_CANCELLATIONS.load(SeqCst)
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_frontend_test_replay_timeout_ms() -> u32 {
    REPLAY_TIMEOUT_MS.load(SeqCst)
}
