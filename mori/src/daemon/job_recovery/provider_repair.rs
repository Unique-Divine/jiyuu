//! Choose provider repair work from a closed graph snapshot.

use std::ffi::CStr;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Pending,
    Settled,
    Repair,
    Reconcile,
    WildcardBlocked(&'static CStr),
}

enum Generation {
    Current,
    Missing,
    Changed,
    Unknown,
}

fn decide_named(
    peers: impl Iterator<Item = Option<Generation>>,
    reverse_pending: bool,
) -> Decision {
    let mut missing = false;
    let mut stale = false;
    for peer in peers {
        match peer {
            Some(Generation::Current) => {}
            Some(Generation::Missing) => missing = true,
            Some(Generation::Changed | Generation::Unknown) => stale = true,
            None => return Decision::Pending,
        }
    }
    if missing {
        Decision::Pending
    } else if stale {
        Decision::Repair
    } else if reverse_pending {
        Decision::Reconcile
    } else {
        Decision::Settled
    }
}

fn decide_wildcard(peers: impl Iterator<Item = Generation>) -> Decision {
    let mut missing = false;
    for peer in peers {
        match peer {
            Generation::Current => {}
            Generation::Missing => missing = true,
            Generation::Unknown => {
                return Decision::WildcardBlocked(c"wildcard_unknown_peer");
            }
            Generation::Changed => {
                return Decision::WildcardBlocked(
                    c"wildcard_generation_changed",
                );
            }
        }
    }
    if missing {
        Decision::Pending
    } else {
        Decision::Reconcile
    }
}

/// Selections with more targets wait for an explicit run.
const MAX_TARGETS: usize = 4096;

/// The last selection a project linked, and what it saw of each provider.
#[derive(Default)]
pub(crate) struct Saved {
    /// `None` for an entry that is not a string.
    pub(crate) targets: Vec<Option<String>>,
    /// The generation of each provider at that time, in saved order.
    pub(crate) observed: Vec<(String, Option<String>)>,
    pub(crate) reverse_pending: bool,
}

/// `generation` reads the generation a project has now, if it can.
pub(crate) fn decide(
    project: &str,
    saved: &Saved,
    valid_name: impl Fn(&str) -> bool,
    generation: impl Fn(&str) -> Option<String>,
) -> Decision {
    if saved.targets.len() > MAX_TARGETS {
        return Decision::Pending;
    }
    let compare = |name: &str, observed: Option<&str>| match (
        generation(name),
        observed,
    ) {
        (None, _) => Generation::Missing,
        (Some(_), None) => Generation::Unknown,
        (Some(now), Some(observed)) if now == observed => Generation::Current,
        _ => Generation::Changed,
    };
    if let [Some(only)] = &saved.targets[..]
        && only == "*"
    {
        if !saved.reverse_pending {
            return Decision::Settled;
        }
        return decide_wildcard(saved.observed.iter().map(
            |(name, observed)| match observed {
                Some(observed) => compare(name, Some(observed)),
                None => Generation::Unknown,
            },
        ));
    }
    let peers = saved.targets.iter().map(|target| {
        let name = target.as_deref().filter(|name| valid_name(name))?;
        if name == project {
            return Some(Generation::Current);
        }
        let observed = saved
            .observed
            .iter()
            .find(|(peer, _)| peer == name)
            .and_then(|(_, observed)| observed.as_deref());
        Some(compare(name, observed))
    });
    decide_named(peers, saved.reverse_pending)
}

#[cfg(test)]
mod tests {
    use super::{Decision::*, Generation::*, *};

    #[test]
    fn named_missing_peer_defers_stale_selection_in_either_order() {
        for peers in [[Changed, Missing], [Missing, Changed], [Unknown, Missing]]
        {
            assert_eq!(decide_named(peers.into_iter().map(Some), true), Pending);
        }
    }

    #[test]
    fn named_repair_precedes_reverse_reconciliation() {
        for stale in [Changed, Unknown] {
            assert_eq!(decide_named([Some(stale)].into_iter(), true), Repair);
        }
        assert_eq!(
            decide_named([Some(Current), None].into_iter(), true),
            Pending
        );
        assert_eq!(decide_named([Some(Current)].into_iter(), true), Reconcile);
        assert_eq!(decide_named(std::iter::empty(), false), Settled);
    }

    #[test]
    fn wildcard_uses_first_definitive_block_in_observation_order() {
        assert_eq!(
            decide_wildcard([Missing, Unknown, Changed].into_iter()),
            WildcardBlocked(c"wildcard_unknown_peer")
        );
        assert_eq!(
            decide_wildcard([Missing, Changed, Unknown].into_iter()),
            WildcardBlocked(c"wildcard_generation_changed")
        );
        assert_eq!(decide_wildcard([Current, Missing].into_iter()), Pending);
        assert_eq!(decide_wildcard([Current].into_iter()), Reconcile);
        assert_eq!(decide_wildcard(std::iter::empty()), Reconcile);
    }

    fn saved(
        targets: &[Option<&str>],
        observed: &[(&str, Option<&str>)],
        reverse_pending: bool,
    ) -> Decision {
        let own = |text: &str| text.to_owned();
        let saved = Saved {
            targets: targets.iter().map(|name| name.map(own)).collect(),
            observed: observed
                .iter()
                .map(|(name, seen)| (own(name), seen.map(own)))
                .collect(),
            reverse_pending,
        };
        decide(
            "me",
            &saved,
            |name| !name.is_empty() && !name.contains('\0'),
            |name| (name != "gone").then(|| "g2".to_owned()),
        )
    }

    #[test]
    fn a_selection_compares_each_target_with_its_observation() {
        let seen = [("a", Some("g2")), ("b", Some("g1")), ("gone", None)];
        assert_eq!(saved(&[Some("a"), Some("me")], &seen, false), Settled);
        assert_eq!(saved(&[Some("a")], &seen, true), Reconcile);
        assert_eq!(saved(&[Some("a"), Some("b")], &seen, true), Repair);
        assert_eq!(saved(&[Some("new")], &seen, false), Repair);
        assert_eq!(saved(&[Some("b"), Some("gone")], &seen, true), Pending);
        for invalid in [None, Some(""), Some("a\0")] {
            assert_eq!(saved(&[Some("b"), invalid], &seen, true), Pending);
        }
        assert_eq!(saved(&[], &seen, true), Reconcile);
        let many = vec![Some("a"); MAX_TARGETS + 1];
        assert_eq!(saved(&many[1..], &seen, false), Settled);
        assert_eq!(saved(&many, &seen, false), Pending);
    }

    #[test]
    fn a_wildcard_selection_checks_every_observed_provider() {
        let all = [Some("*")];
        assert_eq!(saved(&all, &[("b", None)], false), Settled);
        assert_eq!(saved(&all, &[("a", Some("g2"))], true), Reconcile);
        assert_eq!(
            saved(&all, &[("gone", None)], true),
            WildcardBlocked(c"wildcard_unknown_peer")
        );
        assert_eq!(
            saved(&all, &[("gone", Some("g1")), ("b", Some("g1"))], true),
            WildcardBlocked(c"wildcard_generation_changed")
        );
        // Beside other targets, the wildcard is an ordinary unknown name.
        assert_eq!(saved(&[Some("*"), Some("a")], &[], false), Repair);
    }
}
