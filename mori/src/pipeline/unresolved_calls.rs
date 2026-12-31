//! Which unresolved calls of a file Mori stores. The list has a fixed size, and
//! a call that got an edge after all is not in it.

use std::collections::{HashMap, HashSet};

const MAX_SITES: usize = 1000;
/// The most bytes that the stored JSON of one file may take.
const MAX_BYTES: usize = 128 * 1024;
/// The brackets of the list, and the entry that says that it was cut.
const LIST_BYTES: usize = 2 + 32;
/// Keys, numbers and punctuation of one entry.
const SITE_BYTES: usize = 256;

/// A place in the source. Offsets count in the raw or the preprocessed text.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Span {
    start: u32,
    end: u32,
    origin: u32,
}

/// A call that the type resolver could not resolve.
struct Missing<'a> {
    caller: &'a [u8],
    leaf: &'a [u8],
    reason: Option<&'a [u8]>,
    span: Span,
}

/// A call that the extractor found.
#[derive(Clone, Copy)]
struct Call<'a> {
    leaf: &'a [u8],
    caller: Option<&'a [u8]>,
    /// The best guess for the target.
    candidate: Option<&'a [u8]>,
    span: Span,
    has_edge: bool,
}

/// An entry of the list: positions in the missing calls and the found calls.
#[derive(Debug, PartialEq)]
struct Site {
    missing: usize,
    call: Option<usize>,
}

/// The most bytes that a text takes in JSON.
fn json_bytes(text: &[u8]) -> usize {
    let width = |b: &u8| match b {
        0..0x20 => 6,
        b'"' | b'\\' => 2,
        _ => 1,
    };
    text.iter().map(width).sum()
}

fn site_bytes(
    missing: &Missing,
    caller: &[u8],
    candidate: Option<&[u8]>,
) -> usize {
    let reason = missing.reason.unwrap_or(b"unresolved");
    let texts = [caller, missing.leaf, reason, candidate.unwrap_or_default()];
    SITE_BYTES + texts.into_iter().map(json_bytes).sum::<usize>()
}

/// The entries of the list, and whether it was cut.
fn sites<'a>(
    missing: impl Iterator<Item = (usize, Missing<'a>)>,
    calls: impl Iterator<Item = (usize, Call<'a>)>,
) -> (Vec<Site>, bool) {
    let mut is_cut = false;
    let mut bytes = LIST_BYTES;
    let mut selected = Vec::new();
    for (index, site) in missing {
        let size = site_bytes(&site, site.caller, None);
        if selected.len() == MAX_SITES || size > MAX_BYTES - bytes {
            is_cut = true;
            break;
        }
        bytes += size;
        selected.push((index, site));
    }
    if selected.is_empty() {
        return (Vec::new(), is_cut);
    }
    // The resolver can name an outer function as the caller, so the place, the
    // name and the origin connect both lists. Two calls at one place are
    // ambiguous, and neither may hide an entry.
    let mut found: HashMap<_, Option<Option<(usize, Call)>>> = selected
        .iter()
        .map(|(_, site)| ((site.leaf, site.span), None))
        .collect();
    for (index, call) in calls {
        if let Some(place) = found.get_mut(&(call.leaf, call.span)) {
            let is_first = place.is_none();
            *place = Some(is_first.then_some((index, call)));
        }
    }
    let mut bytes = LIST_BYTES;
    let mut seen = HashSet::new();
    let mut sites = Vec::new();
    for (index, site) in &selected {
        let call = found[&(site.leaf, site.span)].flatten();
        if call.is_some_and(|(_, call)| call.has_edge) {
            continue;
        }
        let caller = call.and_then(|(_, call)| call.caller);
        let caller = caller.unwrap_or(site.caller);
        let candidate = call.and_then(|(_, call)| call.candidate);
        let size = site_bytes(site, caller, candidate);
        if size > MAX_BYTES - bytes {
            is_cut = true;
        } else if seen.insert((caller, site.leaf, site.span)) {
            bytes += size;
            sites.push(Site {
                missing: *index,
                call: call.map(|(index, _)| index),
            });
        }
    }
    (sites, is_cut)
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::{Call, Missing, Span, sites};
    use crate::delta_rows_ffi::bytes;
    use std::ffi::{c_char, c_int, c_void};
    use std::mem::MaybeUninit;

    /// Layout of `cbm_unresolved_call_t` in `pipeline_internal.h`.
    #[repr(C)]
    struct CallRow {
        leaf: *const c_char,
        caller: *const c_char,
        reason: *const c_char,
        candidate: *const c_char,
        start: u32,
        end: u32,
        origin: u32,
        has_edge: bool,
    }

    /// Fills the row at an index. False if it does not count.
    type ReadRow =
        unsafe extern "C" fn(*const c_void, c_int, *mut CallRow) -> bool;
    /// Writes an entry. The call is -1 if none matches. False if it cannot.
    type PutSite = unsafe extern "C" fn(*mut c_void, c_int, c_int) -> bool;

    #[repr(C)]
    struct Source {
        missing: ReadRow,
        missing_count: c_int,
        call: ReadRow,
        call_count: c_int,
        put: PutSite,
    }

    /// # Safety
    /// `read` accepts `data` and every index below `count`, and the texts live
    /// for `'a`.
    unsafe fn rows<'a, T>(
        read: ReadRow,
        count: c_int,
        data: *const c_void,
        make: impl Fn(&CallRow) -> T + 'a,
    ) -> impl Iterator<Item = (usize, T)> + 'a
    where
        T: 'a,
    {
        (0..count).filter_map(move |index| {
            let mut row = MaybeUninit::uninit();
            // SAFETY: the caller upholds it, and `read` fills the row before it
            // returns true.
            unsafe {
                read(data, index, row.as_mut_ptr())
                    .then(|| (index as usize, make(row.assume_init_ref())))
            }
        })
    }

    /// 1 if the list was cut, 0 if not, -1 if an entry could not be written.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_unresolved_sites(
        source: *const Source,
        data: *mut c_void,
    ) -> c_int {
        // SAFETY: C lends the source, its data and all texts for this call.
        unsafe {
            let source = &*source;
            let text =
                |text: *const c_char| (!text.is_null()).then(|| bytes(text));
            let span = |row: &CallRow| Span {
                start: row.start,
                end: row.end,
                origin: row.origin,
            };
            let missing =
                rows(source.missing, source.missing_count, data, |row| {
                    Missing {
                        caller: bytes(row.caller),
                        leaf: bytes(row.leaf),
                        reason: text(row.reason),
                        span: span(row),
                    }
                });
            let calls = rows(source.call, source.call_count, data, |row| Call {
                leaf: bytes(row.leaf),
                caller: text(row.caller),
                candidate: text(row.candidate),
                span: span(row),
                has_edge: row.has_edge,
            });
            let (sites, is_cut) = sites(missing, calls);
            let written = sites.iter().all(|site| {
                let call = site.call.map_or(-1, |index| index as c_int);
                (source.put)(data, site.missing as c_int, call)
            });
            if written { c_int::from(is_cut) } else { -1 }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: u32) -> Span {
        Span {
            start,
            end: start + 1,
            origin: 0,
        }
    }

    fn missing(caller: &'static str, start: u32) -> Missing<'static> {
        Missing {
            caller: caller.as_bytes(),
            leaf: b"pay",
            reason: None,
            span: at(start),
        }
    }

    fn call(start: u32, has_edge: bool) -> Call<'static> {
        Call {
            leaf: b"pay",
            caller: Some(b"shop.run"),
            candidate: None,
            span: at(start),
            has_edge,
        }
    }

    fn listed(
        missing: Vec<Missing>,
        calls: Vec<Call>,
    ) -> (Vec<(usize, Option<usize>)>, bool) {
        let (sites, is_cut) = sites(
            missing.into_iter().enumerate(),
            calls.into_iter().enumerate(),
        );
        let pairs = sites.iter().map(|site| (site.missing, site.call));
        (pairs.collect(), is_cut)
    }

    #[test]
    fn only_a_call_with_an_edge_leaves_the_list() {
        let all = || vec![missing("a", 1), missing("a", 5), missing("a", 9)];
        let calls = vec![call(1, true), call(5, false)];
        assert_eq!(listed(all(), calls), (vec![(1, Some(1)), (2, None)], false));
        // Two calls at one place say nothing about either.
        let calls = vec![call(1, true), call(1, true), call(1, true)];
        assert_eq!(listed(all(), calls).0.len(), 3);
        // Another origin is another place.
        let mut other = call(1, true);
        other.span.origin = 1;
        assert_eq!(listed(all(), vec![other]).0.len(), 3);
    }

    #[test]
    fn the_same_call_is_listed_once() {
        // Both callers are the function that the extractor found.
        let both = || vec![missing("outer", 1), missing("inner", 1)];
        assert_eq!(listed(both(), vec![call(1, false)]).0, [(0, Some(0))]);
        assert_eq!(listed(both(), Vec::new()).0.len(), 2);
    }

    #[test]
    fn a_long_list_is_cut_and_says_so() {
        let many = |count| (0..count).map(|i| missing("a", 2 * i)).collect();
        // By bytes: 256 and the texts `a`, `pay` and `unresolved` for each.
        let fit = (MAX_BYTES - LIST_BYTES) / (SITE_BYTES + 14);
        assert_eq!(listed(many(fit as u32), Vec::new()).0.len(), fit);
        assert!(!listed(many(fit as u32), Vec::new()).1);
        let (sites, is_cut) = listed(many(fit as u32 + 1), Vec::new());
        assert_eq!((sites.len(), is_cut), (fit, true));
        let mut huge = missing("a", 1);
        let quotes = vec![b'"'; MAX_BYTES / 2];
        huge.reason = Some(&quotes);
        assert_eq!(listed(vec![huge], Vec::new()), (Vec::new(), true));
    }
}
