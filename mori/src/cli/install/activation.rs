//! Reservation and mutation ordering shared by install and uninstall.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Diagnostic {
    Busy,
    Refused,
    Partial,
    MutationFailed,
}

pub(super) trait Operations {
    type Lease;

    fn reserve(&mut self) -> (i32, Option<Self::Lease>);
    fn release(&mut self, lease: Self::Lease);
    fn diagnostic(&mut self, failure: Diagnostic);
}

pub(super) fn guard<T: Operations>(
    ops: &mut T,
    mutate: impl FnOnce(&mut T) -> i32,
) -> i32 {
    let (status, lease) = ops.reserve();
    let lease = match (status, lease) {
        (1, Some(lease)) => lease,
        (_, lease) => {
            if let Some(lease) = lease {
                ops.release(lease);
            }
            ops.diagnostic(if status == 0 {
                Diagnostic::Busy
            } else {
                Diagnostic::Refused
            });
            return 1;
        }
    };
    let result = mutate(ops);
    ops.release(lease);
    match result {
        0 => {}
        2 => ops.diagnostic(Diagnostic::Partial),
        _ => ops.diagnostic(Diagnostic::MutationFailed),
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        reserve_status: i32,
        lease: bool,
        held: bool,
        released: usize,
        last_diagnostic: Option<Diagnostic>,
    }

    impl Operations for Fake {
        type Lease = ();

        fn reserve(&mut self) -> (i32, Option<Self::Lease>) {
            self.held = self.lease;
            (self.reserve_status, self.lease.then_some(()))
        }

        fn release(&mut self, _: Self::Lease) {
            assert!(self.held);
            self.held = false;
            self.released += 1;
        }

        fn diagnostic(&mut self, failure: Diagnostic) {
            assert!(!self.held);
            self.last_diagnostic = Some(failure);
        }
    }

    #[test]
    fn cli_activation_refuses_unsafe_cohort_reservation() {
        let mut fake = Fake {
            reserve_status: -1,
            ..Fake::default()
        };
        assert_eq!(guard(&mut fake, |_| panic!("mutation after refusal")), 1);
        assert_eq!(fake.released, 0);
        assert_eq!(fake.last_diagnostic, Some(Diagnostic::Refused));
    }

    #[test]
    fn cli_activation_distinguishes_busy_from_reservation_failure_issue1537() {
        let mut fake = Fake::default();
        assert_eq!(guard(&mut fake, |_| panic!("mutation after busy")), 1);
        assert_eq!(fake.last_diagnostic, Some(Diagnostic::Busy));
        fake.reserve_status = -1;
        fake.lease = true;
        assert_eq!(guard(&mut fake, |_| panic!("mutation after refusal")), 1);
        assert_eq!(fake.last_diagnostic, Some(Diagnostic::Refused));
        assert_eq!(fake.released, 1);
    }

    #[test]
    fn cli_activation_releases_maintenance_lease_after_success() {
        let mut fake = Fake {
            reserve_status: 1,
            lease: true,
            ..Fake::default()
        };
        assert_eq!(
            guard(&mut fake, |ops| {
                assert!(ops.held);
                0
            }),
            0
        );
        assert_eq!(fake.released, 1);
        assert!(!fake.held);
        assert_eq!(fake.last_diagnostic, None);
    }

    #[test]
    fn cli_activation_releases_maintenance_lease_when_mutation_fails() {
        let mut fake = Fake {
            reserve_status: 1,
            lease: true,
            ..Fake::default()
        };
        for (result, diagnostic) in
            [(7, Diagnostic::MutationFailed), (2, Diagnostic::Partial)]
        {
            assert_eq!(
                guard(&mut fake, |ops| {
                    assert!(ops.held);
                    result
                }),
                result
            );
            assert!(!fake.held);
            assert_eq!(fake.last_diagnostic, Some(diagnostic));
        }
        assert_eq!(fake.released, 2);
    }
}
