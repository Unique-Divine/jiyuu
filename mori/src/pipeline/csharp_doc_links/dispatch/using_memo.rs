//! Remember the result of a region's using lookup for the current file.

use super::{Context, Found, NONE, Query};
use crate::ffi_output;
use crate::native_hash_table::{
    HashTable, cbm_ht_create, cbm_ht_free, cbm_ht_get, cbm_ht_set,
};
use crate::native_type_registry::{Arena, cbm_arena_alloc};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::Write;
use std::ptr;

pub(super) const KEY_CAPACITY: usize = 513 + 128;

#[repr(C)]
struct Memo {
    steps: *mut *mut HashTable,
    arena: *mut Arena,
    off: *mut bool,
}

#[repr(C)]
struct UsingStep {
    region: c_int,
    directives: *const c_void,
    count: c_int,
    index: *const c_void,
    unit: *const c_void,
}

#[repr(C)]
struct StepApi {
    scan: unsafe extern "C" fn(
        *const Context,
        *const c_void,
        c_int,
        *const c_void,
        *const Query,
        *mut Found,
    ),
    scan_unit: unsafe extern "C" fn(
        *const Context,
        *const c_void,
        *const Query,
        *mut Found,
    ),
    work: unsafe extern "C" fn(u64),
}

unsafe extern "C" {
    fn cbm_arena_strdup(arena: *mut Arena, key: *const c_char) -> *mut c_char;
    fn cbm_arena_init_lazy(arena: *mut Arena, block_size: usize);
    fn cbm_arena_destroy(arena: *mut Arena);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_memo_init(
    memo: *const Memo,
    block_size: usize,
) {
    // SAFETY: The view addresses writable memo storage owned by this pass.
    let memo = unsafe { &*memo };
    unsafe {
        ffi_output::write(memo.steps, ptr::null_mut());
        ffi_output::write(memo.off, false);
        cbm_arena_init_lazy(memo.arena, block_size);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_memo_destroy(memo: *const Memo) {
    // SAFETY: The pass has finished using the initialized memo.
    let memo = unsafe { &*memo };
    unsafe {
        cbm_ht_free(*memo.steps);
        cbm_arena_destroy(memo.arena);
        ffi_output::write(memo.steps, ptr::null_mut());
        ffi_output::write(memo.off, false);
    }
}

fn key_at(
    key: &mut [u8; KEY_CAPACITY],
    context: &Context,
    step: &UsingStep,
    query: &Query,
) -> Option<()> {
    let unit = if step.unit.is_null() {
        NONE
    } else {
        context.unit
    };
    let mut rest = key.as_mut_slice();
    write!(rest, "{}|{}|{}|", context.file_index, step.region, unit).ok()?;
    write_query_key(rest, context, query)
}

pub(super) fn write_query_key(
    mut rest: &mut [u8],
    context: &Context,
    query: &Query,
) -> Option<()> {
    let kind = if query.kind == 0 { b'-' } else { query.kind };
    write!(
        rest,
        "{}|{}|{}|{}|{}{}{}",
        context.unit,
        context.group,
        u8::from(context.product),
        query.arity,
        u8::from(query.types_only),
        u8::from(query.statics),
        u8::from(query.constructors),
    )
    .ok()?;
    rest.write_all(&[kind, b'|']).ok()?;
    // SAFETY: The search query borrows a NUL-terminated name.
    let name = unsafe { CStr::from_ptr(query.name) };
    rest.write_all(name.to_bytes_with_nul()).ok()
}

impl Memo {
    fn find(&self, key: *const c_char) -> Option<Found> {
        // SAFETY: The native arena and hash entries live for the current file.
        let table = unsafe { *self.steps };
        if table.is_null() {
            return None;
        }
        unsafe { cbm_ht_get(table, key).cast::<Found>().as_ref().copied() }
    }

    fn store(&self, key: *const c_char, found: Found) -> bool {
        // SAFETY: A file's memo is used by one worker. The arena retains both
        // the copied key and value until the file is finished.
        unsafe {
            if (*self.steps).is_null() {
                *self.steps = cbm_ht_create(16);
                if (*self.steps).is_null() {
                    return false;
                }
            }
            let key = cbm_arena_strdup(self.arena, key);
            let value =
                cbm_arena_alloc(self.arena, size_of::<Found>()).cast::<Found>();
            if key.is_null() || value.is_null() {
                return false;
            }
            ffi_output::write(value, found);
            cbm_ht_set(*self.steps, key, value.cast());
            cbm_ht_get(*self.steps, key) == value.cast()
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_using_step(
    api: *const StepApi,
    context: *const Context,
    memo: *const Memo,
    step: *const UsingStep,
    query: *const Query,
    found: *mut Found,
) {
    // SAFETY: The caller keeps the context, query, and accumulator live. The
    // optional memo borrows the current worker's native hash and arena.
    let (api, context, memo, step, query) =
        unsafe { (&*api, &*context, memo.as_ref(), &*step, &*query) };
    let mut key = [0; KEY_CAPACITY];
    let memo = memo.filter(|memo| {
        !unsafe { *memo.off } && key_at(&mut key, context, step, query).is_some()
    });
    // SAFETY: The native hash table borrows the initialized stack key.
    unsafe { ffi_output::written(key.as_ptr(), key.len()) };
    let key = key.as_ptr().cast();
    if let Some(memo) = memo {
        unsafe { (api.work)(1) };
        if let Some(hit) = memo.find(key) {
            unsafe { ffi_output::write(found, hit) };
            return;
        }
    }

    unsafe {
        (api.scan)(
            context,
            step.directives,
            step.count,
            step.index,
            query,
            found,
        )
    };
    if !step.unit.is_null() && unsafe { (*found).count } <= 1 {
        unsafe { (api.scan_unit)(context, step.unit, query, found) };
    }
    if let Some(memo) = memo {
        unsafe { *memo.off = !memo.store(key, *found) };
    }
}
