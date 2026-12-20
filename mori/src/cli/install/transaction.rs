//! Removal-transaction steps uninstall runs while sessions are stopped.

use std::io::Write;

pub(super) const OK: i32 = 0;
pub(super) const DEFERRED: i32 = 1;

/// One staged removal of the installed executable.
pub(super) trait Transaction {
    fn commit(&mut self) -> i32;
    fn finalize(&mut self) -> i32;
    fn deferred_path(&self) -> Option<String>;
    /// Restore or discard whatever is pending. A failed close keeps the
    /// transaction open so the caller still owns its recovery state.
    fn close(&mut self) -> i32;
}

pub(super) struct Hooks<'a> {
    pub err: &'a mut dyn Write,
    pub log_deferred: fn(&str),
    /// Exits the process without returning through the activation guard, so
    /// the maintenance lease is never released over an uncertain executable.
    pub fail_stop: fn(&str) -> !,
}

pub(super) fn abort<T: Transaction>(transaction: &mut Option<T>) -> bool {
    let Some(open) = transaction else { return true };
    if open.close() != OK {
        return false;
    }
    *transaction = None;
    true
}

pub(super) fn abort_or_fail_stop<T: Transaction>(
    transaction: &mut Option<T>,
    component: &str,
    fail_stop: fn(&str) -> !,
) {
    if !abort(transaction) {
        fail_stop(component);
    }
}

pub(super) fn commit_removal<T: Transaction>(
    transaction: Option<&mut T>,
) -> bool {
    transaction.is_some_and(|open| open.commit() == OK)
}

pub(super) fn finalize_committed_or_fail_stop<T: Transaction>(
    transaction: &mut Option<T>,
    component: &str,
    hooks: &mut Hooks<'_>,
) {
    let Some(open) = transaction else { return };
    let status = open.finalize();
    if status != OK && status != DEFERRED {
        // The committed removal already matches the configuration writes
        // before it. Never roll it back once finalize reports uncertainty.
        (hooks.fail_stop)(component);
    }
    if status == DEFERRED {
        let deferred = open.deferred_path();
        (hooks.log_deferred)(deferred.as_deref().unwrap_or("unknown"));
        let _ = writeln!(
            hooks.err,
            "warning: old executable cleanup was deferred until reboot: {}",
            deferred.as_deref().unwrap_or("unknown path")
        );
    }
    abort_or_fail_stop(transaction, component, hooks.fail_stop);
}

#[cfg(feature = "native-engine-abi")]
#[path = "transaction_native.rs"]
pub(super) mod native;

#[cfg(test)]
#[path = "transaction_test.rs"]
mod tests;
