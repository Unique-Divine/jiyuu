//! Schedule startup and deferred provider repair on the daemon recovery thread.

pub(crate) const STOPPING: u8 = 1 << 0;
pub(crate) const REQUESTED: u8 = 1 << 1;
pub(crate) const SETTLED: u8 = 1 << 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Finish,
    Rescan,
    Wait,
}

fn decide(flags: u8) -> Decision {
    if flags & STOPPING != 0 {
        Decision::Finish
    } else if flags & REQUESTED != 0 {
        Decision::Rescan
    } else if flags & SETTLED != 0 {
        Decision::Finish
    } else {
        Decision::Wait
    }
}

pub(crate) trait Recovery {
    fn stopping(&self) -> bool;
    /// Returns whether there is a project list to retry from.
    fn run_batch(&mut self, full_scan: bool) -> bool;
    fn retry_deadline(&self) -> u64;
    /// Take the pending request and act on the decision in one critical
    /// section. If it is to finish, the next request must see a completed
    /// thread and start a new one, so nothing may follow it.
    fn check(&mut self, decide: fn(u8) -> Decision) -> Decision;
    /// Wait a little. Returns true once the deadline has passed.
    fn wait_tick(&self, retry_at: u64) -> bool;
    fn finish(&mut self);
}

pub(crate) fn run(run: &mut impl Recovery) {
    let mut rescan = true;
    let mut have_projects = false;
    while !run.stopping() {
        have_projects = run.run_batch(rescan || !have_projects);
        let retry_at = run.retry_deadline();
        rescan = loop {
            match run.check(decide) {
                Decision::Finish => return,
                Decision::Rescan => break true,
                Decision::Wait if run.wait_tick(retry_at) => break false,
                Decision::Wait => {}
            }
        };
    }
    run.finish();
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::cell::RefCell;

    #[derive(Debug, PartialEq, Eq)]
    enum Call {
        Stopping,
        Scan(bool),
        Check(Decision),
        Wait,
        Finish,
    }

    struct Harness {
        flags: Vec<u8>,
        stop: bool,
        calls: RefCell<Vec<Call>>,
    }

    impl Harness {
        fn drive(flags: &[u8], stop: bool) -> Vec<Call> {
            let mut harness = Harness {
                flags: flags.to_vec(),
                stop,
                calls: RefCell::default(),
            };
            run(&mut harness);
            harness.calls.into_inner()
        }
    }

    impl Recovery for Harness {
        fn stopping(&self) -> bool {
            self.calls.borrow_mut().push(Call::Stopping);
            self.stop
        }

        fn run_batch(&mut self, full_scan: bool) -> bool {
            self.calls.borrow_mut().push(Call::Scan(full_scan));
            true
        }

        fn retry_deadline(&self) -> u64 {
            1
        }

        fn check(&mut self, decide: fn(u8) -> Decision) -> Decision {
            let decision = decide(self.flags.remove(0));
            self.calls.borrow_mut().push(Call::Check(decision));
            decision
        }

        fn wait_tick(&self, _: u64) -> bool {
            self.calls.borrow_mut().push(Call::Wait);
            true
        }

        fn finish(&mut self) {
            self.calls.borrow_mut().push(Call::Finish);
        }
    }

    #[test]
    fn driver_rescans_settled_batch_then_finishes_under_the_final_check() {
        assert_eq!(
            Harness::drive(
                &[REQUESTED | SETTLED, STOPPING | REQUESTED | SETTLED],
                false
            ),
            [
                Call::Stopping,
                Call::Scan(true),
                Call::Check(Decision::Rescan),
                Call::Stopping,
                Call::Scan(true),
                Call::Check(Decision::Finish),
            ]
        );
    }

    #[test]
    fn a_retry_reuses_the_pending_list() {
        assert_eq!(
            Harness::drive(&[0, SETTLED], false)[2..],
            [
                Call::Check(Decision::Wait),
                Call::Wait,
                Call::Stopping,
                Call::Scan(false),
                Call::Check(Decision::Finish),
            ]
        );
    }

    #[test]
    fn a_stopped_daemon_finishes_without_a_scan() {
        assert_eq!(Harness::drive(&[], true), [Call::Stopping, Call::Finish]);
    }

    #[test]
    fn shutdown_takes_priority_over_a_pending_rescan() {
        assert_eq!(decide(STOPPING | REQUESTED), Decision::Finish);
        assert_eq!(decide(STOPPING | REQUESTED | SETTLED), Decision::Finish);
    }

    #[test]
    fn a_new_request_rescans_even_after_the_pending_list_settles() {
        assert_eq!(decide(REQUESTED), Decision::Rescan);
        assert_eq!(decide(REQUESTED | SETTLED), Decision::Rescan);
    }

    #[test]
    fn retry_waits_only_while_unsettled_and_without_a_new_request() {
        assert_eq!(decide(0), Decision::Wait);
        assert_eq!(decide(SETTLED), Decision::Finish);
    }
}
