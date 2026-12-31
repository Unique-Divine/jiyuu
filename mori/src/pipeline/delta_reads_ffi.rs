//! C entry points of [`crate::delta_reads`]. Failures are -1, as in C, and
//! results live in the caller's arena.

use crate::delta_reads as reads;
use crate::delta_rows_ffi::{FAILED, Store, bytes, connection, list, owned};
use crate::envjoin::{ImageRow, ReaderRow, SetRow, props_hold};
use crate::native_type_registry::{Arena, cbm_arena_alloc, cbm_arena_strdup};
use rusqlite::Connection;
use std::ffi::{CString, c_char, c_int};
use std::ptr::null_mut;

/// # Safety
/// `arena` is live.
unsafe fn text(arena: *mut Arena, value: Vec<u8>) -> Option<*const c_char> {
    // SAFETY: `owned` returns a string from `CString::into_raw`, and the arena
    // copies it.
    unsafe {
        let value = CString::from_raw(owned(value));
        let copy = cbm_arena_strdup(arena, value.as_ptr());
        (!copy.is_null()).then_some(copy.cast_const())
    }
}

/// Copy `items` into the arena. An empty list is null. `None` means that the
/// arena is full or the count does not fit.
///
/// # Safety
/// `arena` is live.
unsafe fn array<T>(arena: *mut Arena, items: Vec<T>) -> Option<(*mut T, c_int)> {
    let count = c_int::try_from(items.len()).ok()?;
    if count == 0 {
        return Some((null_mut(), 0));
    }
    // SAFETY: the arena aligns every allocation for the pointers and 64-bit
    // ids of these rows, and the new block does not overlap `items`.
    unsafe {
        let copy: *mut T =
            cbm_arena_alloc(arena, items.len() * size_of::<T>()).cast();
        if copy.is_null() {
            return None;
        }
        copy.copy_from_nonoverlapping(items.as_ptr(), items.len());
        Some((copy, count))
    }
}

type Strings = fn(&Connection, &[u8]) -> rusqlite::Result<Vec<Vec<u8>>>;

/// # Safety
/// C lends the store, the project and the arena.
unsafe fn strings(
    store: Store,
    project: *const c_char,
    arena: *mut Arena,
    out: &mut *mut *const c_char,
    read: Strings,
) -> c_int {
    *out = null_mut();
    // SAFETY: the caller upholds it.
    let copied = unsafe {
        connection(store)
            .and_then(|db| read(&db, bytes(project)).ok())
            .and_then(|found| {
                found.into_iter().map(|value| text(arena, value)).collect()
            })
            .and_then(|found: Vec<_>| array(arena, found))
    };
    let Some((items, count)) = copied else {
        return FAILED;
    };
    *out = items;
    count
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_build_decl_files(
    store: Store,
    project: *const c_char,
    arena: *mut Arena,
    out: &mut *mut *const c_char,
) -> c_int {
    // SAFETY: C lends every argument for this call.
    unsafe { strings(store, project, arena, out, reads::build_decl_files) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_image_components(
    store: Store,
    project: *const c_char,
    arena: *mut Arena,
    out: &mut *mut *const c_char,
) -> c_int {
    // SAFETY: C lends every argument for this call.
    unsafe { strings(store, project, arena, out, reads::image_components) }
}

/// The three arrays of `cbm_envjoin_base_t`. C keeps the arena and copies
/// these over after a success.
#[repr(C)]
struct BaseRows {
    sets: *mut SetRow,
    set_count: c_int,
    images: *mut ImageRow,
    image_count: c_int,
    readers: *mut ReaderRow,
    reader_count: c_int,
}

/// # Safety
/// `arena` is live.
unsafe fn base_rows(
    arena: *mut Arena,
    base: reads::EnvJoinBase,
) -> Option<BaseRows> {
    // SAFETY: the caller upholds it.
    unsafe {
        let sets: Option<Vec<_>> = base
            .sets
            .into_iter()
            .map(
                |reads::Input {
                     ids: [node],
                     texts: [path, props],
                 }| {
                    Some(SetRow {
                        node,
                        path: text(arena, path)?,
                        props: text(arena, props)?,
                    })
                },
            )
            .collect();
        let images: Option<Vec<_>> = base
            .images
            .into_iter()
            .map(
                |reads::Input {
                     ids: [owner, image],
                     texts: [props],
                 }| {
                    Some(ImageRow {
                        owner,
                        image,
                        props: text(arena, props)?,
                    })
                },
            )
            .collect();
        let readers: Option<Vec<_>> = base
            .readers
            .into_iter()
            .map(
                |reads::Input {
                     ids: [reader],
                     texts: [file, key],
                 }| {
                    Some(ReaderRow {
                        reader,
                        file: text(arena, file)?,
                        key: text(arena, key)?,
                    })
                },
            )
            .collect();
        let (sets, set_count) = array(arena, sets?)?;
        let (images, image_count) = array(arena, images?)?;
        let (readers, reader_count) = array(arena, readers?)?;
        Some(BaseRows {
            sets,
            set_count,
            images,
            image_count,
            readers,
            reader_count,
        })
    }
}

/// Fill `out` and return 0, or return -1 and leave `out` alone.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_delta_envjoin_base(
    store: Store,
    project: *const c_char,
    arena: *mut Arena,
    out: &mut BaseRows,
) -> c_int {
    // SAFETY: C lends every argument for this call.
    let rows = unsafe {
        connection(store)
            .and_then(|db| reads::envjoin_base(&db, bytes(project)).ok())
            .and_then(|base| base_rows(arena, base))
    };
    let Some(rows) = rows else { return FAILED };
    *out = rows;
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_image_holds_any(
    store: Store,
    project: *const c_char,
    paths: *const *const c_char,
    path_count: c_int,
) -> c_int {
    let Some(len) = usize::try_from(path_count).ok().filter(|&n| n > 0) else {
        return 0;
    };
    // SAFETY: C lends the store and all strings for this call.
    unsafe {
        let paths = list(paths, len);
        connection(store)
            .and_then(|db| {
                reads::any_image_files(&db, bytes(project), |props| {
                    paths.iter().any(|path| props_hold(props, path))
                })
                .ok()
            })
            .map_or(FAILED, c_int::from)
    }
}
