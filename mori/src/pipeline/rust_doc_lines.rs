//! Build the line indexes for re-extracted Rust files using the native arena.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::{mem, slice};

#[repr(C)]
pub(crate) struct Event {
    line: u32,
    order: c_int,
    module: c_int,
}

#[repr(C)]
pub(crate) struct Span {
    pub(super) from: u32,
    pub(super) module: c_int,
}

#[repr(C)]
pub(super) struct Scope {
    pub(super) start: u32,
    pub(super) end: u32,
    pub(super) item: c_int,
    pub(super) impl_id: c_int,
}

#[repr(C)]
pub(crate) struct Note {
    pub(super) line: u32,
    pub(super) text: *const c_char,
}

#[repr(C)]
pub(crate) struct Module {
    pub(super) parent: c_int,
    pub(super) start: u32,
    pub(super) end: u32,
}

#[repr(C)]
pub(crate) struct Item {
    pub(super) start: u32,
    pub(super) test: bool,
}

#[repr(C)]
pub(crate) struct LineInput {
    pub(super) mod_base: c_int,
    pub(super) nmods: c_int,
    pub(super) item_first: c_int,
    pub(super) item_count: c_int,
    pub(super) scopes: *mut Scope,
    pub(super) scope_count: c_int,
    pub(super) locals: *mut Note,
    pub(super) local_count: c_int,
    pub(super) unowned: *mut Note,
    pub(super) unowned_count: c_int,
}

#[repr(C)]
pub(crate) struct LineCounts {
    pub(super) spans: c_int,
    pub(super) tests: c_int,
}

unsafe extern "C" fn compare_scopes(
    left: *const c_void,
    right: *const c_void,
) -> c_int {
    // SAFETY: qsort passes two initialized scope records.
    let (left, right) =
        unsafe { (&*left.cast::<Scope>(), &*right.cast::<Scope>()) };
    (left.start, left.end).cmp(&(right.start, right.end)) as c_int
}

unsafe fn sort_notes(notes: *mut Note, count: c_int) {
    if count > 1 {
        // SAFETY: the caller provides a mutable range of initialized notes with live C strings.
        let notes = unsafe { slice::from_raw_parts_mut(notes, count as usize) };
        notes.sort_unstable_by(|left, right| {
            left.line.cmp(&right.line).then_with(|| {
                let (left, right) = unsafe {
                    (CStr::from_ptr(left.text), CStr::from_ptr(right.text))
                };
                left.to_bytes().cmp(right.to_bytes())
            })
        });
    }
}

/// The host provides one file's initialized ranges and non-overlapping output buffers.
/// `events` holds two entries per non-root module, `spans` one more entry than
/// `events`, and `tests` one entry per item. Output buffers may be uninitialized.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_file_lines(
    host: *const c_void,
    input: &LineInput,
    module: unsafe extern "C" fn(*const c_void, c_int) -> Module,
    item: unsafe extern "C" fn(*const c_void, c_int) -> Item,
    events: *mut Event,
    spans: *mut Span,
    tests: *mut u32,
) -> LineCounts {
    let mut event_count = 0;
    for offset in 1..input.nmods {
        let id = input.mod_base + offset;
        let module = unsafe { module(host, id) };
        if module.parent < 0 {
            continue;
        }
        // Leave inner modules first, then enter outer modules first at a shared line.
        unsafe {
            events.add(event_count).write(Event {
                line: module.start,
                order: offset,
                module: id,
            });
            events.add(event_count + 1).write(Event {
                line: module.end.wrapping_add(1),
                order: -offset,
                module: module.parent,
            });
        }
        event_count += 2;
    }
    unsafe {
        spans.write(Span {
            from: 0,
            module: input.mod_base,
        });
        if event_count > 0 {
            let events = slice::from_raw_parts_mut(events, event_count);
            events.sort_unstable_by_key(|event| (event.line, event.order));
            for (i, event) in events.iter().enumerate() {
                spans.add(i + 1).write(Span {
                    from: event.line,
                    module: event.module,
                });
            }
        }
        if input.scope_count > 1 {
            // Equal extents can hold distinct items. Keep the host's qsort tie order.
            libc::qsort(
                input.scopes.cast(),
                input.scope_count as usize,
                mem::size_of::<Scope>(),
                Some(compare_scopes),
            );
        }
        sort_notes(input.locals, input.local_count);
        sort_notes(input.unowned, input.unowned_count);
    }

    let mut test_count = 0;
    for id in input.item_first..input.item_first + input.item_count {
        let item = unsafe { item(host, id) };
        if item.test {
            unsafe { tests.add(test_count).write(item.start) };
            test_count += 1;
        }
    }
    if test_count > 1 {
        unsafe { slice::from_raw_parts_mut(tests, test_count) }.sort_unstable();
    }
    LineCounts {
        spans: (event_count + 1) as c_int,
        tests: test_count as c_int,
    }
}
