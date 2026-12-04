//! Select qualified-name prefixes over native registry rows.

use std::ffi::{c_char, c_int};
use std::slice;

use crate::native_type_registry::TypeRegistry;

#[repr(C)]
struct PrefixQuery {
    registry: *const TypeRegistry,
    prefix: *const c_char,
    length: usize,
    types: bool,
    direct: bool,
}

unsafe extern "C" {
    fn cbm_registry_prefix_qn(
        query: &PrefixQuery,
        sorted: bool,
        index: c_int,
    ) -> *const c_char;
    fn cbm_registry_prefix_row_index(query: &PrefixQuery, index: c_int)
    -> c_int;
    fn strcmp(left: *const c_char, right: *const c_char) -> c_int;
    fn strncmp(left: *const c_char, right: *const c_char, len: usize) -> c_int;
    fn strchr(value: *const c_char, ch: c_int) -> *mut c_char;
}

struct Walk<'a> {
    query: &'a PrefixQuery,
    visits: Option<&'a mut u64>,
}

impl Walk<'_> {
    fn name(&mut self, sorted: bool, index: c_int) -> *const c_char {
        if let Some(visits) = self.visits.as_deref_mut() {
            *visits = visits.wrapping_add(1);
        }
        // SAFETY: Each walk receives the native bounds for the selected rows.
        unsafe { cbm_registry_prefix_qn(self.query, sorted, index) }
    }

    fn bound(
        &mut self,
        mut lo: c_int,
        mut hi: c_int,
        before: impl Fn(*const c_char) -> bool,
    ) -> Option<c_int> {
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let name = self.name(true, mid);
            if name.is_null() {
                return None;
            }
            if before(name) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Some(lo)
    }

    fn start(&mut self, count: c_int) -> Option<c_int> {
        let prefix = self.query.prefix;
        // SAFETY: The prefix and each non-null row name are live C strings.
        self.bound(0, count, |name| unsafe { strcmp(name, prefix) < 0 })
    }

    fn matches(&self, name: *const c_char) -> bool {
        // SAFETY: A non-null row name and the supplied prefix are C strings.
        !name.is_null()
            && unsafe {
                strncmp(name, self.query.prefix, self.query.length) == 0
            }
    }

    fn nested_dot(&self, name: *const c_char) -> *const c_char {
        if !self.query.direct {
            return std::ptr::null();
        }
        // SAFETY: The caller matched the prefix before using its byte length.
        unsafe { strchr(name.add(self.query.length), c_int::from(b'.')) }
    }

    fn scan(&mut self, start: c_int, end: c_int) -> c_int {
        for index in start..end {
            let name = self.name(false, index);
            if self.matches(name) && self.nested_dot(name).is_null() {
                return index;
            }
        }
        -1
    }
}

// C lends the query, registry strings, and optional writable visit counter to
// each entry point. The supplied ranges refer to that registry's live arrays.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_registry_rust_prefix_exists(
    query: &PrefixQuery,
    covered: c_int,
    sorted_count: c_int,
    total: c_int,
    visits: *mut u64,
) -> bool {
    // SAFETY: The counter is optional and uniquely borrowed by this call.
    let mut walk = Walk {
        query,
        visits: unsafe { visits.as_mut() },
    };
    let Some(start) = walk.start(sorted_count) else {
        return walk.scan(0, total) >= 0;
    };
    if start < sorted_count {
        let name = walk.name(true, start);
        if walk.matches(name) {
            return true;
        }
    }
    walk.scan(covered, total) >= 0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_registry_rust_prefix_start(
    query: &PrefixQuery,
    sorted_count: c_int,
    visits: *mut u64,
) -> c_int {
    // SAFETY: The counter is optional and uniquely borrowed by this call.
    let mut walk = Walk {
        query,
        visits: unsafe { visits.as_mut() },
    };
    walk.start(sorted_count).unwrap_or(-1)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_registry_rust_prefix_collect(
    query: &PrefixQuery,
    mut pos: c_int,
    sorted_count: c_int,
    covered: c_int,
    indices: *mut c_int,
    capacity: c_int,
    visits: *mut u64,
) -> c_int {
    // SAFETY: The counter is optional and uniquely borrowed by this call.
    let mut walk = Walk {
        query,
        visits: unsafe { visits.as_mut() },
    };
    let mut count = 0;
    while pos < sorted_count {
        let name = walk.name(true, pos);
        if name.is_null() {
            return -1;
        }
        if !walk.matches(name) {
            break;
        }
        let dot = walk.nested_dot(name);
        if !dot.is_null() {
            // Include the separating dot so A-b and AB stay visible around A.child.
            // SAFETY: strchr returned a pointer into this name.
            let length = unsafe { dot.offset_from(name) } as usize + 1;
            // SAFETY: The names are live strings and length stops within name.
            let Some(next) =
                walk.bound(pos + 1, sorted_count, |candidate| unsafe {
                    strncmp(candidate, name, length) <= 0
                })
            else {
                return -1;
            };
            pos = next;
            continue;
        }
        // SAFETY: pos is in the sorted storage supplied by C.
        let index = unsafe { cbm_registry_prefix_row_index(query, pos) };
        if !(0..covered).contains(&index) {
            return -1;
        }
        if !indices.is_null() {
            if count >= capacity {
                return -1;
            }
            // SAFETY: C lends capacity slots. Write without reading old storage.
            unsafe { indices.add(count as usize).write(index) };
        }
        count += 1;
        pos += 1;
    }
    if !indices.is_null() {
        // SAFETY: This pass initialized every slot up to count.
        unsafe { slice::from_raw_parts_mut(indices, count as usize) }
            .sort_unstable();
    }
    count
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_registry_rust_prefix_scan(
    query: &PrefixQuery,
    start: c_int,
    end: c_int,
    visits: *mut u64,
) -> c_int {
    // SAFETY: The counter is optional and uniquely borrowed by this call.
    let mut walk = Walk {
        query,
        visits: unsafe { visits.as_mut() },
    };
    walk.scan(start, end)
}
