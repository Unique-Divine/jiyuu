//! Retry contained index worker failures without releasing the daemon's job reservation.

pub(crate) mod provider_repair;

/// What one supervised attempt leaves for the recovery to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Attempt {
    Stop,
    Cancelled,
    Retry,
}

#[derive(Clone, Copy)]
pub(crate) struct Summary {
    pub(crate) has_response: bool,
    pub(crate) unsafe_terminal: bool,
    pub(crate) quarantined: bool,
}

/// The job being recovered. It owns the worker, its files and cancellation.
pub(crate) trait Recovery {
    fn cancel_requested(&mut self) -> bool;
    fn mark_cancelled(&mut self);
    fn clear_marker(&mut self) -> bool;
    fn attempt(&mut self) -> Attempt;
    fn record_suspects(&mut self, index: u32) -> bool;
    fn finish_attempts(&mut self) -> Summary;
    fn try_partial(&mut self);
}

pub(crate) fn recover(run: &mut impl Recovery, max_attempts: u32) {
    for index in 0..max_attempts {
        if run.cancel_requested() {
            run.mark_cancelled();
            break;
        }
        if !run.clear_marker() {
            break;
        }
        match run.attempt() {
            Attempt::Retry if run.record_suspects(index) => {}
            Attempt::Cancelled => {
                run.mark_cancelled();
                break;
            }
            _ => break,
        }
    }
    let summary = run.finish_attempts();
    if !summary.has_response && !summary.unsafe_terminal && summary.quarantined {
        run.try_partial();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[derive(Debug, PartialEq, Eq)]
    enum Call {
        CheckCancellation,
        ClearMarker,
        Attempt,
        Record(u32),
        MarkCancelled,
        FinishAttempts,
        Partial,
    }

    #[derive(PartialEq, Eq)]
    enum Fault {
        CancelBeforeAttempt(usize),
        ClearMarker,
        RecordSuspects,
    }

    struct Harness {
        fault: Option<Fault>,
        checks: usize,
        attempts: VecDeque<Attempt>,
        summary: Summary,
        calls: Vec<Call>,
    }

    impl Recovery for Harness {
        fn cancel_requested(&mut self) -> bool {
            self.calls.push(Call::CheckCancellation);
            let check = self.checks;
            self.checks += 1;
            self.fault == Some(Fault::CancelBeforeAttempt(check))
        }

        fn mark_cancelled(&mut self) {
            self.calls.push(Call::MarkCancelled);
            self.summary.unsafe_terminal = true;
        }

        fn clear_marker(&mut self) -> bool {
            self.calls.push(Call::ClearMarker);
            self.fault != Some(Fault::ClearMarker)
        }

        fn attempt(&mut self) -> Attempt {
            self.calls.push(Call::Attempt);
            self.attempts.pop_front().unwrap_or(Attempt::Stop)
        }

        fn record_suspects(&mut self, index: u32) -> bool {
            self.calls.push(Call::Record(index));
            self.fault != Some(Fault::RecordSuspects)
        }

        fn finish_attempts(&mut self) -> Summary {
            self.calls.push(Call::FinishAttempts);
            self.summary
        }

        fn try_partial(&mut self) {
            self.calls.push(Call::Partial);
        }
    }

    fn run(
        attempts: impl Into<VecDeque<Attempt>>,
        cap: u32,
        summary: Summary,
        fault: Option<Fault>,
    ) -> Vec<Call> {
        let mut harness = Harness {
            fault,
            checks: 0,
            attempts: attempts.into(),
            summary,
            calls: Vec::new(),
        };
        recover(&mut harness, cap);
        harness.calls
    }

    #[test]
    fn retry_budget_finishes_attempts_before_partial_index() {
        let calls = run(
            [Attempt::Retry, Attempt::Retry],
            1,
            Summary {
                has_response: false,
                unsafe_terminal: false,
                quarantined: true,
            },
            None,
        );
        assert_eq!(
            calls,
            [
                Call::CheckCancellation,
                Call::ClearMarker,
                Call::Attempt,
                Call::Record(0),
                Call::FinishAttempts,
                Call::Partial,
            ]
        );
    }

    #[test]
    fn cancelled_worker_cannot_publish_a_partial_index() {
        let calls = run(
            [Attempt::Cancelled, Attempt::Retry],
            2,
            Summary {
                has_response: false,
                unsafe_terminal: false,
                quarantined: true,
            },
            None,
        );
        assert_eq!(
            calls,
            [
                Call::CheckCancellation,
                Call::ClearMarker,
                Call::Attempt,
                Call::MarkCancelled,
                Call::FinishAttempts,
            ]
        );
    }

    #[test]
    fn cancellation_between_attempts_prevents_another_spawn() {
        let calls = run(
            [Attempt::Retry, Attempt::Retry],
            2,
            Summary {
                has_response: false,
                unsafe_terminal: false,
                quarantined: true,
            },
            Some(Fault::CancelBeforeAttempt(1)),
        );
        assert_eq!(
            calls,
            [
                Call::CheckCancellation,
                Call::ClearMarker,
                Call::Attempt,
                Call::Record(0),
                Call::CheckCancellation,
                Call::MarkCancelled,
                Call::FinishAttempts,
            ],
        );
    }

    #[test]
    fn marker_failure_prevents_worker_spawn() {
        let calls = run(
            [Attempt::Retry],
            2,
            Summary {
                has_response: false,
                unsafe_terminal: false,
                quarantined: false,
            },
            Some(Fault::ClearMarker),
        );
        assert_eq!(
            calls,
            [
                Call::CheckCancellation,
                Call::ClearMarker,
                Call::FinishAttempts
            ]
        );
    }

    #[test]
    fn retries_stop_when_the_worker_yields_no_more_suspects() {
        let calls = run(
            [Attempt::Retry, Attempt::Retry],
            2,
            Summary {
                has_response: false,
                unsafe_terminal: false,
                quarantined: true,
            },
            Some(Fault::RecordSuspects),
        );
        assert_eq!(
            calls,
            [
                Call::CheckCancellation,
                Call::ClearMarker,
                Call::Attempt,
                Call::Record(0),
                Call::FinishAttempts,
                Call::Partial,
            ]
        );
    }

    #[test]
    fn terminal_worker_results_bypass_retries_and_partial_indexing() {
        for (has_response, unsafe_terminal) in [(true, false), (false, true)] {
            let calls = run(
                [Attempt::Stop, Attempt::Retry],
                2,
                Summary {
                    has_response,
                    unsafe_terminal,
                    quarantined: true,
                },
                None,
            );
            assert_eq!(
                calls,
                [
                    Call::CheckCancellation,
                    Call::ClearMarker,
                    Call::Attempt,
                    Call::FinishAttempts,
                ]
            );
        }
    }
}
