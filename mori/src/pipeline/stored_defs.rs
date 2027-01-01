//! The stored definitions of the files that an update does not read again.

use std::thread;

/// Runs `job(worker, item)` for each item and returns the results in the order
/// of the items. A worker takes every `workers`-th item. If one does not start,
/// the caller does its items and those of all later workers; the second value
/// is the number of that worker. `refuse` is a worker that must not start.
fn spread<R: Send>(
    items: usize,
    workers: usize,
    stack: usize,
    refuse: Option<usize>,
    job: impl Fn(usize, usize) -> R + Sync,
) -> (Vec<R>, Option<usize>) {
    let workers = workers.clamp(1, items.max(1));
    let run = |worker: usize| -> Vec<R> {
        (worker..items)
            .step_by(workers)
            .map(|item| job(worker, item))
            .collect()
    };
    let run = &run;
    thread::scope(|scope| {
        let started: Vec<_> = (0..workers)
            .map_while(|worker| {
                if refuse == Some(worker) {
                    return None;
                }
                thread::Builder::new()
                    .stack_size(stack)
                    .spawn_scoped(scope, move || run(worker))
                    .ok()
            })
            .collect();
        let first_left = started.len();
        let left: Vec<_> = (first_left..workers).map(run).collect();
        let mut parts: Vec<_> = started
            .into_iter()
            .map(|worker| worker.join().expect("a worker does not panic"))
            .chain(left)
            .map(Vec::into_iter)
            .collect();
        let done = (0..items)
            .map(|item| parts[item % workers].next().expect("one per item"))
            .collect();
        (done, (first_left < workers).then_some(first_left))
    })
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::spread;
    use crate::closure_execute::DecodedRows;
    use crate::definition_order::FileDefs;
    use crate::delta_rows_ffi::{self, bytes};
    use crate::name_users::list;
    use crate::store_file_records_ffi::SurfaceRow;
    use std::collections::HashSet;
    use std::ffi::{c_char, c_int, c_void};
    use std::ptr;

    /// Decodes a row into the memory of a worker and returns the number of its
    /// definitions, or -1. The arguments are the context, the worker, the
    /// position among the rows that are read, the row and the definitions.
    type Decode = unsafe extern "C" fn(
        *mut c_void,
        c_int,
        c_int,
        *const SurfaceRow,
        *mut *const c_void,
    ) -> c_int;

    unsafe extern "C" {
        fn cbm_lsp_surface_add_rust_modules(
            modules: *mut c_void,
            row: *const SurfaceRow,
        );
    }

    /// The rows of the files that the update keeps, with their definitions.
    struct StoredDefs<'a> {
        rows: Vec<&'a SurfaceRow>,
        defs: Vec<*const c_void>,
        counts: Vec<c_int>,
    }

    /// What the workers share. The rows do not change, and each worker has its
    /// own memory in the context.
    struct Shared<'a>(&'a [&'a SurfaceRow], *mut c_void);
    // SAFETY: see above.
    unsafe impl Sync for Shared<'_> {}

    struct Decoded(*const c_void, c_int);
    // SAFETY: the definitions are in memory that outlives the workers, and only
    // the caller reads them.
    unsafe impl Send for Decoded {}

    /// Decodes the rows whose file is not in `stale`. `refuse` is a worker that
    /// must not start, or -1. `unstarted` gets the first one that did not.
    ///
    /// # Safety
    /// The caller lends all lists until it frees the result. `decode` can run on
    /// `workers` threads at once, each with its own number.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_stored_defs_read<'a>(
        rows: *const SurfaceRow,
        row_count: c_int,
        stale: *const *const c_char,
        stale_count: c_int,
        workers: c_int,
        stack: usize,
        refuse: c_int,
        decode: Decode,
        context: *mut c_void,
        decoded: &mut DecodedRows,
        unstarted: &mut c_int,
    ) -> *mut StoredDefs<'a> {
        // SAFETY: the caller upholds it.
        unsafe {
            let stale: HashSet<_> =
                delta_rows_ffi::list(stale, stale_count.max(0) as usize)
                    .into_iter()
                    .collect();
            let rows: Vec<_> = list(rows, row_count)
                .iter()
                .filter(|row| !stale.contains(bytes(row.path())))
                .collect();
            let shared = Shared(&rows, context);
            let shared = &shared;
            let (found, left) = spread(
                rows.len(),
                workers.max(1) as usize,
                stack,
                usize::try_from(refuse).ok(),
                |worker, at| {
                    let Shared(rows, context) = shared;
                    let mut defs = ptr::null();
                    let count = decode(
                        *context,
                        worker as c_int,
                        at as c_int,
                        rows[at],
                        &mut defs,
                    );
                    Decoded(defs, count)
                },
            );
            let (defs, counts): (Vec<_>, Vec<_>) =
                found.into_iter().map(|row| (row.0, row.1)).unzip();
            *unstarted = left.map_or(-1, |worker| worker as c_int);
            let stored = Box::new(StoredDefs { rows, defs, counts });
            *decoded = DecodedRows {
                counts: stored.counts.as_ptr(),
                count: stored.counts.len() as c_int,
            };
            Box::into_raw(stored)
        }
    }

    /// The path of the row at `at`.
    #[unsafe(no_mangle)]
    extern "C" fn cbm_rust_stored_defs_path(
        stored: &StoredDefs,
        at: c_int,
    ) -> *const c_char {
        stored.rows[at as usize].path()
    }

    /// Puts the definitions behind each other into `out`, tells in `files` which
    /// belong to which file, and adds all rows to `modules`. Returns the number
    /// of files with definitions.
    ///
    /// # Safety
    /// Each count is at least 0. `out` has room for all definitions of `size`
    /// bytes, and `files` for all rows.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_stored_defs_place(
        stored: &StoredDefs,
        out: *mut u8,
        size: usize,
        files: *mut FileDefs,
        modules: *mut c_void,
    ) -> c_int {
        let (mut file_count, mut len) = (0, 0);
        for (at, &row) in stored.rows.iter().enumerate() {
            // SAFETY: the caller upholds it.
            unsafe {
                cbm_lsp_surface_add_rust_modules(modules, row);
                let count = stored.counts[at];
                if count > 0 {
                    let to = out.add(len * size);
                    let bytes = count as usize * size;
                    ptr::copy_nonoverlapping(stored.defs[at].cast(), to, bytes);
                    files.add(file_count).write(FileDefs {
                        path: row.path(),
                        defs: to.cast(),
                        count,
                    });
                    file_count += 1;
                    len += count as usize;
                }
            }
        }
        file_count as c_int
    }

    /// # Safety
    /// `stored` comes from `cbm_rust_stored_defs_read` or is null.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_stored_defs_free(stored: *mut StoredDefs) {
        if !stored.is_null() {
            // SAFETY: the caller upholds it.
            drop(unsafe { Box::from_raw(stored) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_keep_the_order_of_the_items() {
        for items in [0, 1, 2, 7, 64] {
            for workers in [0, 1, 3, 8, 100] {
                let used = workers.clamp(1, items.max(1));
                for refuse in [None, Some(0), Some(1), Some(7), Some(200)] {
                    let (done, left) = spread(
                        items,
                        workers,
                        1 << 18,
                        refuse,
                        |worker, item| {
                            assert_eq!(worker, item % used);
                            item * 2
                        },
                    );
                    assert!(done.iter().copied().eq((0..items).map(|i| i * 2)));
                    assert_eq!(left, refuse.filter(|&worker| worker < used));
                }
            }
        }
    }
}
