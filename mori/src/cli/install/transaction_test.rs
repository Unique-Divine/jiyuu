use super::*;
use crate::install::activation::{Diagnostic, Operations, guard};

#[derive(Default)]
struct Fake {
    commit: i32,
    finalize: i32,
    close: i32,
    deferred: Option<String>,
    calls: Vec<&'static str>,
}

impl Transaction for Fake {
    fn commit(&mut self) -> i32 {
        self.calls.push("commit");
        self.commit
    }
    fn finalize(&mut self) -> i32 {
        self.calls.push("finalize");
        self.finalize
    }
    fn deferred_path(&self) -> Option<String> {
        self.deferred.clone()
    }
    fn close(&mut self) -> i32 {
        self.calls.push("close");
        self.close
    }
}

fn stop(component: &str) -> ! {
    panic!("fail stop: {component}")
}

fn no_log(_: &str) {}

fn stops_with(component: &str, run: impl FnOnce()) {
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
        .expect_err("expected a fail stop");
    assert_eq!(
        panic.downcast_ref::<String>().map(String::as_str),
        Some(format!("fail stop: {component}").as_str())
    );
}

#[test]
fn abort_releases_only_a_closed_transaction() {
    assert!(abort::<Fake>(&mut None));
    let mut open = Some(Fake::default());
    assert!(abort(&mut open));
    assert!(open.is_none());
    let mut stuck = Some(Fake {
        close: -3,
        ..Fake::default()
    });
    assert!(!abort(&mut stuck));
    assert!(stuck.is_some());
}

#[test]
fn commit_removal_needs_a_transaction_and_an_ok_commit() {
    assert!(!commit_removal::<Fake>(None));
    assert!(commit_removal(Some(&mut Fake::default())));
    assert!(!commit_removal(Some(&mut Fake {
        commit: -3,
        ..Fake::default()
    })));
}

#[test]
fn finalize_reports_deferred_cleanup_then_closes() {
    for (deferred, expected) in [
        (Some("/bin/old".to_string()), "/bin/old"),
        (None, "unknown path"),
    ] {
        let mut err = Vec::new();
        let mut open = Some(Fake {
            finalize: DEFERRED,
            deferred,
            ..Fake::default()
        });
        finalize_committed_or_fail_stop(
            &mut open,
            "finalize",
            &mut Hooks {
                err: &mut err,
                log_deferred: no_log,
                fail_stop: stop,
            },
        );
        assert!(open.is_none());
        assert_eq!(
            String::from_utf8(err).unwrap(),
            format!(
                "warning: old executable cleanup was deferred until reboot: {expected}\n"
            )
        );
    }
}

#[test]
fn finalize_failure_stops_without_rolling_back() {
    let mut open = Some(Fake {
        finalize: -3,
        ..Fake::default()
    });
    stops_with("finalize", || {
        finalize_committed_or_fail_stop(
            &mut open,
            "finalize",
            &mut Hooks {
                err: &mut Vec::new(),
                log_deferred: no_log,
                fail_stop: stop,
            },
        )
    });
    assert_eq!(open.unwrap().calls, ["finalize"]);
}

struct Lease {
    released: bool,
}

impl Operations for Lease {
    type Lease = ();
    fn reserve(&mut self) -> (i32, Option<()>) {
        (1, Some(()))
    }
    fn release(&mut self, _: ()) {
        self.released = true;
    }
    fn diagnostic(&mut self, _: Diagnostic) {}
}

// A transaction whose recovery cannot finish must not return through the
// guard: that would release the lease over an uncertain executable.
#[test]
fn cli_activation_cleanup_failure_fail_stops_before_lease_release() {
    let mut lease = Lease { released: false };
    stops_with("activation_transaction_recovery_test", || {
        guard(&mut lease, |_| {
            let mut stuck = Some(Fake {
                close: -3,
                ..Fake::default()
            });
            abort_or_fail_stop(
                &mut stuck,
                "activation_transaction_recovery_test",
                stop,
            );
            0
        });
    });
    assert!(!lease.released);
}
