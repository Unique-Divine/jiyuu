//! Observe recovery and cancellation in isolated frontend tests.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};

static ROUTED_CANCELLATIONS: AtomicU64 = AtomicU64::new(0);
static REPLAY_TIMEOUT_MS: AtomicU32 = AtomicU32::new(0);

pub(super) fn note_cancellation() {
    ROUTED_CANCELLATIONS.fetch_add(1, SeqCst);
}

pub(super) fn note_replay(timeout_ms: u32) {
    REPLAY_TIMEOUT_MS.store(timeout_ms, SeqCst);
}

pub(super) fn routed_cancellations() -> u64 {
    ROUTED_CANCELLATIONS.load(SeqCst)
}

pub(super) fn replay_timeout_ms() -> u32 {
    REPLAY_TIMEOUT_MS.load(SeqCst)
}
