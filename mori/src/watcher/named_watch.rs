//! Reconcile a complete named watch snapshot under the daemon application mutex.

/// One requested watch.
pub(crate) struct Check {
    pub(crate) valid: bool,
    pub(crate) present: bool,
    /// An earlier snapshot already accepted it and waits for its checkout.
    pub(crate) was_pending: bool,
}

pub(crate) enum Added<W> {
    /// It was named before, so an undo leaves it alone.
    Kept,
    Deferred,
    New(W),
}

pub(crate) trait Registry {
    type Watch: Copy;
    fn check(&mut self, index: usize) -> Check;
    /// `None` rejects the whole snapshot.
    fn add(&mut self, index: usize, present: bool)
    -> Option<Added<Self::Watch>>;
    fn undo(&mut self, watch: Self::Watch);
    /// `deferred` has one entry for each requested watch.
    fn commit(&mut self, deferred: &[bool]);
}

/// Apply all requested watches, or none. The caller holds the mutex.
pub(crate) fn reconcile<R: Registry>(registry: &mut R, count: usize) -> bool {
    let mut present = Vec::with_capacity(count);
    let mut deferred = Vec::with_capacity(count);
    for index in 0..count {
        let check = registry.check(index);
        if !check.valid && !check.was_pending {
            return false;
        }
        present.push(check.present);
        deferred.push(!check.valid);
    }
    let mut applied = Vec::new();
    for index in 0..count {
        if deferred[index] {
            continue;
        }
        match registry.add(index, present[index]) {
            Some(Added::Kept) => {}
            Some(Added::Deferred) => deferred[index] = true,
            Some(Added::New(watch)) => applied.push(watch),
            None => {
                for watch in applied.into_iter().rev() {
                    registry.undo(watch);
                }
                return false;
            }
        }
    }
    registry.commit(&deferred);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Eq)]
    enum Call {
        Check(usize),
        Add(usize, bool),
        Undo(usize),
        Commit(Vec<bool>),
    }

    #[derive(Default)]
    struct Harness {
        invalid: Option<usize>,
        rejected: Option<usize>,
        calls: Vec<Call>,
    }

    impl Registry for Harness {
        type Watch = usize;

        fn check(&mut self, index: usize) -> Check {
            self.calls.push(Call::Check(index));
            Check {
                valid: index != 1 && self.invalid != Some(index),
                present: index != 2,
                was_pending: index == 1,
            }
        }

        fn add(&mut self, index: usize, present: bool) -> Option<Added<usize>> {
            self.calls.push(Call::Add(index, present));
            match index {
                _ if self.rejected == Some(index) => None,
                2 => Some(Added::Deferred),
                4 => Some(Added::Kept),
                _ => Some(Added::New(index)),
            }
        }

        fn undo(&mut self, watch: usize) {
            self.calls.push(Call::Undo(watch));
        }

        fn commit(&mut self, deferred: &[bool]) {
            self.calls.push(Call::Commit(deferred.to_vec()));
        }
    }

    #[test]
    fn failed_registration_rolls_back_in_reverse_without_committing() {
        let mut harness = Harness {
            rejected: Some(5),
            ..Harness::default()
        };
        assert!(!reconcile(&mut harness, 6));
        assert_eq!(
            harness.calls[6..],
            [
                Call::Add(0, true),
                Call::Add(2, false),
                Call::Add(3, true),
                Call::Add(4, true),
                Call::Add(5, true),
                Call::Undo(3),
                Call::Undo(0),
            ]
        );
    }

    #[test]
    fn pending_and_absent_watches_are_deferred() {
        let mut harness = Harness::default();
        assert!(reconcile(&mut harness, 4));
        assert_eq!(
            harness.calls.last(),
            Some(&Call::Commit(vec![false, true, true, false]))
        );
    }

    #[test]
    fn a_new_invalid_watch_rejects_the_snapshot_before_any_change() {
        let mut harness = Harness {
            invalid: Some(3),
            ..Harness::default()
        };
        assert!(!reconcile(&mut harness, 5));
        assert_eq!(harness.calls, [0, 1, 2, 3].map(Call::Check));
    }
}
