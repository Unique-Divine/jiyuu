//! Collect trait bounds from Rust generic and where clauses.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{self, null};

use crate::ffi_output;
use crate::native_type_registry::{Arena, cbm_arena_alloc, cbm_arena_strdup};
use crate::node_helpers::cbm_arena_strndup;
use crate::rust_statement::cbm_rust_statement_resolve_path;

type Name = *const c_char;

#[repr(C)]
#[derive(Clone, Copy)]
struct Bound {
    parameter: Name,
    trait_name: Name,
}

#[repr(C)]
struct Bounds {
    arena: *mut Arena,
    entries: *mut *mut Bound,
    count: *mut c_int,
}

unsafe extern "C" {
    fn cbm_rust_bounds_view(ctx: *mut c_void) -> Bounds;
}

impl Bounds {
    /// # Safety
    /// The caller lends live strings and exclusive access to the native table.
    unsafe fn record(&self, parameter: Name, trait_name: Name) {
        if parameter.is_null() || trait_name.is_null() {
            return;
        }
        // SAFETY: The view holds the initialized fields of the current context.
        unsafe {
            let count = *self.count;
            let Some(next) = count.checked_add(1) else {
                return;
            };
            let index = count as usize;
            if index.is_multiple_of(8) {
                let Some(bytes) = (index + 8).checked_mul(size_of::<Bound>())
                else {
                    return;
                };
                let grown = cbm_arena_alloc(self.arena, bytes).cast::<Bound>();
                if grown.is_null() {
                    return;
                }
                if index > 0 && !(*self.entries).is_null() {
                    ptr::copy_nonoverlapping(*self.entries, grown, index);
                    ffi_output::written(grown, index);
                }
                ffi_output::write(self.entries, grown);
            }
            let row = Bound {
                parameter: cbm_arena_strdup(self.arena, parameter),
                trait_name: cbm_arena_strdup(self.arena, trait_name),
            };
            ffi_output::write((*self.entries).add(index), row);
            ffi_output::write(self.count, next);
        }
    }
}

fn in_name(byte: u8) -> bool {
    // SAFETY: ctype accepts values in the unsigned-char range.
    byte == b'_' || unsafe { libc::isalnum(byte.into()) != 0 }
}

fn trim_bound(mut text: &[u8]) -> &[u8] {
    while let Some(rest) =
        text.strip_prefix(b" ").or_else(|| text.strip_prefix(b"\t"))
    {
        text = rest;
    }
    while let Some(rest) =
        text.strip_suffix(b" ").or_else(|| text.strip_suffix(b"\t"))
    {
        text = rest;
    }
    text
}

/// # Safety
/// The table and resolver context must belong to the same live invocation.
unsafe fn scan_bounds(table: &Bounds, ctx: *mut c_void, text: &[u8]) {
    let mut at = 0;
    while at < text.len() {
        while text.get(at).is_some_and(|&byte| {
            matches!(byte, b' ' | b'\n' | b'<' | b',' | b'>' | b'w')
        }) {
            at += if text.len() - at > 5 && text[at..].starts_with(b"where") {
                5
            } else {
                1
            };
        }
        if at == text.len() {
            break;
        }
        if text[at] == b'\'' {
            at += 1;
            while at < text.len() && in_name(text[at]) {
                at += 1;
            }
            continue;
        }
        let start = at;
        while at < text.len() && in_name(text[at]) {
            at += 1;
        }
        if at == start {
            at += 1;
            continue;
        }
        // SAFETY: The arena owns a terminated copy of the parameter text.
        let parameter = unsafe {
            cbm_arena_strndup(
                table.arena.cast(),
                text[start..at].as_ptr().cast(),
                at - start,
            )
        };
        while matches!(text.get(at), Some(b' ' | b'\t')) {
            at += 1;
        }
        if text.get(at) != Some(&b':') {
            while at < text.len() && !matches!(text[at], b',' | b'>' | b'\n') {
                at += 1;
            }
            continue;
        }

        at += 1;
        let mut start = at;
        let mut depth = 0_usize;
        while at < text.len() {
            match text[at] {
                b'<' | b'(' | b'[' => depth += 1,
                b'>' | b')' | b']' if depth == 0 => break,
                b'>' | b')' | b']' => depth -= 1,
                b'+' | b',' | b'\n' if depth == 0 => {
                    let bound = trim_bound(&text[start..at]);
                    if !bound.is_empty() {
                        // SAFETY: The copy is writable through its terminator.
                        // The resolver and bound table borrow arena-owned names.
                        unsafe {
                            let name = cbm_arena_strndup(
                                table.arena.cast(),
                                bound.as_ptr().cast(),
                                bound.len(),
                            );
                            if !name.is_null() {
                                if let Some(end) =
                                    bound.iter().position(|&byte| byte == b'<')
                                {
                                    ffi_output::write(name.add(end), 0);
                                }
                                let resolved =
                                    cbm_rust_statement_resolve_path(ctx, name);
                                table.record(parameter, resolved);
                            }
                        }
                    }
                    if text[at] != b'+' {
                        break;
                    }
                    start = at + 1;
                }
                _ => {}
            }
            at += 1;
        }
        if matches!(text.get(at), Some(b',' | b'\n')) {
            at += 1;
        }
    }
}

/// # Safety
/// The caller lends a live context and a NUL-terminated name if non-null.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_lookup_type_param_bound(
    ctx: *mut c_void,
    parameter: Name,
) -> Name {
    if ctx.is_null() || parameter.is_null() {
        return null();
    }
    // SAFETY: The table and its borrowed strings live in the native context.
    unsafe {
        let table = cbm_rust_bounds_view(ctx);
        let name = CStr::from_ptr(parameter);
        for index in 0..(*table.count).max(0) as usize {
            let row = &*(*table.entries).add(index);
            if !row.parameter.is_null() && CStr::from_ptr(row.parameter) == name
            {
                return row.trait_name;
            }
        }
    }
    null()
}

/// # Safety
/// The caller lends a live context and NUL-terminated generic clause text.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_collect_bounds_from_text(
    ctx: *mut c_void,
    clause: Name,
) {
    if ctx.is_null() || clause.is_null() {
        return;
    }
    // SAFETY: The original text and context stay live through the whole scan.
    unsafe {
        let table = cbm_rust_bounds_view(ctx);
        scan_bounds(&table, ctx, CStr::from_ptr(clause).to_bytes());
    }
}
