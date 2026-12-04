//! Enumerate LSH candidates in the order used for semantic edge admission.

use std::{ffi::c_int, mem::MaybeUninit};

// The semantic edge pass builds bands in this order and uses the same scratch layout.
pub(super) const BAND_COUNT: usize = 16;
pub(super) const BAND_BITS: usize = 4;
pub(super) const BAND_VALUES: usize = 1 << BAND_BITS;
pub(super) const MAX_CANDIDATES: usize = 200;
pub(super) const SEEN_CAPACITY: usize = 8192;

pub(super) type Bands<'a> = [[&'a [c_int]; BAND_VALUES]; BAND_COUNT];

#[repr(C)]
pub(super) struct Seen {
    pub(super) ids: [c_int; SEEN_CAPACITY],
    pub(super) stamps: [c_int; SEEN_CAPACITY],
}

impl Seen {
    fn insert(&mut self, target: c_int, stamp: c_int) -> bool {
        let mask = SEEN_CAPACITY - 1;
        let first = target as usize & mask;
        // The worker reuses these arrays across sources. A new stamp makes
        // the previous source's slots available without clearing the table.
        for probe in 0..SEEN_CAPACITY {
            let slot = (first + probe) & mask;
            if self.stamps[slot] != stamp {
                self.stamps[slot] = stamp;
                self.ids[slot] = target;
                return true;
            }
            if self.ids[slot] == target {
                return false;
            }
        }
        false
    }
}

/// Each worker uses a distinct nonnegative source index below `c_int::MAX`.
/// Only the returned prefix of the candidate array is initialized.
pub(super) fn collect_candidates(
    bands: &Bands<'_>,
    mut signature: u64,
    source: c_int,
    seen: &mut Seen,
    candidates: &mut [MaybeUninit<c_int>; MAX_CANDIDATES],
) -> usize {
    let stamp = source + 1;
    let mut count = 0;
    for band in bands {
        let bucket = band[signature as usize & (BAND_VALUES - 1)];
        signature >>= BAND_BITS;
        if bucket.len() > MAX_CANDIDATES {
            continue;
        }
        for &target in bucket {
            if target > source && seen.insert(target, stamp) {
                candidates[count].write(target);
                count += 1;
                if count == MAX_CANDIDATES {
                    return count;
                }
            }
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bands<'a>() -> Bands<'a> {
        [[&[]; BAND_VALUES]; BAND_COUNT]
    }

    fn collect(
        bands: &Bands<'_>,
        signature: u64,
        source: c_int,
        seen: &mut Seen,
    ) -> Vec<c_int> {
        let mut output = [MaybeUninit::uninit(); MAX_CANDIDATES];
        let count =
            collect_candidates(bands, signature, source, seen, &mut output);
        output[..count]
            .iter()
            // SAFETY: the collector initializes exactly this prefix.
            .map(|item| unsafe { item.assume_init() })
            .collect()
    }

    #[test]
    fn keeps_band_and_bucket_order_when_candidates_repeat() {
        let mut bands = bands();
        let colliding = SEEN_CAPACITY as c_int + 8;
        let first = [0, 2, 8, colliding];
        let second = [3, 8, 9, colliding];
        bands[0][6] = &first;
        bands[15][11] = &second;
        let signature = 0xb000_0000_0000_0006;
        let mut seen = Seen {
            ids: [0; SEEN_CAPACITY],
            stamps: [0; SEEN_CAPACITY],
        };

        assert_eq!(
            collect(&bands, signature, 2, &mut seen),
            [8, colliding, 3, 9]
        );
        assert_eq!(collect(&bands, signature, 8, &mut seen), [colliding, 9]);
        assert!(collect(&bands, 0, 0, &mut seen).is_empty());
    }

    #[test]
    fn skips_overfull_buckets_and_caps_unique_candidates_across_bands() {
        let mut bands = bands();
        let overfull: Vec<_> = (1..=201).collect();
        let exactly_full: Vec<_> = (200..400).collect();
        let last = [199, 200, 400, 401, 402];
        bands[0][0] = &overfull;
        bands[1][0] = &exactly_full;
        bands[2][0] = &last;
        let mut seen = Seen {
            ids: [0; SEEN_CAPACITY],
            stamps: [0; SEEN_CAPACITY],
        };

        assert_eq!(collect(&bands, 0, 0, &mut seen), exactly_full);
        let expected: Vec<_> = (202..400).chain([400, 401]).collect();
        assert_eq!(collect(&bands, 0, 201, &mut seen), expected);
    }
}
