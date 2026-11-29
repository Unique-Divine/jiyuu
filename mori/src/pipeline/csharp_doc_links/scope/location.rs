//! Find the C# declaration that supplies the cref's local scope.

use super::{NONE, Tables};
use crate::ffi_output;
use std::{ffi::c_int, slice};

#[repr(C)]
#[derive(Clone, Copy)]
pub(in crate::csharp_doc_links) struct Location {
    pub(in crate::csharp_doc_links) region: c_int,
    pub(in crate::csharp_doc_links) enclosing_type: c_int,
    pub(in crate::csharp_doc_links) generic_method: c_int,
    pub(in crate::csharp_doc_links) checked_member: bool,
}

impl Default for Location {
    fn default() -> Self {
        Self {
            region: 0,
            enclosing_type: NONE,
            generic_method: NONE,
            checked_member: false,
        }
    }
}

// The stored scope can carry unordered line numbers. Use the C reader's
// midpoint rule so even those records select the same declaration.
fn first_after(len: usize, before: impl Fn(usize) -> bool) -> usize {
    let (mut lo, mut hi) = (0, len);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if before(mid) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

// SAFETY: Nonempty tables point to initialized rows in the resolver arena.
unsafe fn rows<'a, T>(table: *const T, len: c_int) -> &'a [T] {
    if len == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(table, len as usize) }
    }
}

impl Tables {
    pub(in crate::csharp_doc_links) fn location(
        &self,
        line: u32,
        file_doc: bool,
    ) -> Option<Location> {
        let mut location = Location::default();
        // File docs stand at the file's own scope regardless of their line.
        if file_doc {
            return Some(location);
        }

        // SAFETY: The C index supplies the live, published tables, with
        // nonnegative lengths and validated parent and member indices.
        let (unplaced, types, regions, members, by_start) = unsafe {
            (
                rows(self.unplaced, self.unplaced_count),
                rows(self.types, self.type_count),
                rows(self.regions, self.region_count),
                rows(self.members, self.member_count),
                rows(self.members_by_start, self.member_count),
            )
        };
        let next = first_after(unplaced.len(), |i| unplaced[i].to < line);
        if unplaced.get(next).is_some_and(|span| span.from <= line) {
            return None;
        }

        let mut t =
            first_after(types.len(), |i| types[i].start <= line) as c_int - 1;
        while t >= 0 {
            let ty = &types[t as usize];
            if ty.end >= line {
                location.enclosing_type = t;
                location.region = ty.region;
                break;
            }
            t = ty.outer;
        }
        if t < 0 {
            let mut r =
                first_after(regions.len() - 1, |i| regions[i + 1].start <= line);
            while r > 0 {
                if regions[r].end >= line {
                    location.region = r as c_int;
                    break;
                }
                r = regions[r].parent as usize;
            }
            return Some(location);
        }

        let next = first_after(by_start.len(), |i| {
            members[by_start[i] as usize].start < line
        });
        if let Some(&i) = by_start.get(next) {
            location.checked_member = true;
            let member = &members[i as usize];
            if member.start == line && member.kind == b'c' && member.arity > 0 {
                location.generic_method = i;
            }
        }
        Some(location)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_source_location(
    tables: *const Tables,
    line: u32,
    file_doc: bool,
    out: *mut Location,
) -> bool {
    // SAFETY: C supplies the published tables for this lookup and writable output.
    let Some(location) = (unsafe { &*tables }).location(line, file_doc) else {
        return false;
    };
    unsafe { ffi_output::write(out, location) };
    true
}
