//! Add the rows of files, whose digests come from several threads in a large
//! project.

use super::{
    ERROR, Manifest, cbm_pipeline_frozen_checkpoint, mori_manifest_add_digest,
};
use crate::input_digest::{Stamp, ffi::hash_input};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

/// Below this number of files, threads cost more than they save.
const PARALLEL_MIN_FILES: usize = 64;
/// Rows with this prefix stand for settings that are not files.
const VIRTUAL_PREFIX: &[u8] = b".codebase-memory/.semantic-input/";

/// `cbm_file_info_t`, which only C reads.
#[repr(C)]
struct FileInfo {
    _opaque: [u8; 0],
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_pkgmap_file_at(
        files: *const FileInfo,
        index: c_int,
        full: *mut *const c_char,
    ) -> *const c_char;
    fn cbm_log(level: c_int, message: *const c_char, ...);
}

struct Input<'a> {
    /// Relative to the project. A file without it has no row.
    path: &'a CStr,
    full: Option<&'a CStr>,
}

impl<'a> Input<'a> {
    /// # Safety
    /// Each text is null or terminated, and lives for `'a`.
    unsafe fn new(path: *const c_char, full: *const c_char) -> Self {
        // SAFETY: as the caller promises.
        let text = |text: *const c_char| {
            (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) })
        };
        Input {
            path: text(path).unwrap_or_default(),
            full: text(full),
        }
    }
}

/// Calls `work` for each index on up to `workers` threads, of which this is
/// one. The results have the order of the indexes.
fn in_parallel<T: Send>(
    count: usize,
    workers: usize,
    work: impl Fn(usize) -> T + Sync,
) -> Vec<T> {
    let next = AtomicUsize::new(0);
    let run = || {
        let mut done = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            if index >= count {
                return done;
            }
            done.push((index, work(index)));
        }
    };
    let mut done = thread::scope(|scope| {
        // Without a further thread, those that run do its work.
        let others: Vec<_> = (1..workers)
            .map_while(|_| thread::Builder::new().spawn_scoped(scope, run).ok())
            .collect();
        let mut done = run();
        for other in others {
            done.extend(other.join().expect("a worker does not panic"));
        }
        done
    });
    done.sort_unstable_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, result)| result).collect()
}

/// Adds the row of a file, unless the path has one already.
///
/// # Safety
/// `project` is null or terminated.
unsafe fn add_hashed(
    rows: &mut Manifest,
    project: *const c_char,
    file: &Input,
    digest: Option<(String, Stamp)>,
) -> c_int {
    const LOG_ERROR: c_int = 3;
    let Some((hex, stamp)) = digest else {
        // SAFETY: the texts are terminated, and null ends the list.
        unsafe {
            cbm_log(
                LOG_ERROR,
                c"semantic_manifest.err".as_ptr(),
                c"path".as_ptr(),
                file.full.map_or(ptr::null(), CStr::as_ptr),
                ptr::null::<c_char>(),
            );
        }
        return ERROR;
    };
    if rows.seen.contains(file.path) {
        return 0;
    }
    let Ok(hex) = CString::new(hex) else {
        return ERROR;
    };
    // SAFETY: the texts are terminated, and the function copies them.
    unsafe {
        mori_manifest_add_digest(
            ptr::from_mut(rows).cast(),
            project,
            file.path.as_ptr(),
            hex.as_ptr(),
            stamp.mtime_ns,
            stamp.size,
        )
    }
}

/// # Safety
/// `project` is null or terminated, and `frozen` is null or a live build.
unsafe fn add_file(
    rows: &mut Manifest,
    project: *const c_char,
    file: &Input,
    frozen: *mut c_void,
) -> c_int {
    // SAFETY: the caller keeps the build, and null is allowed.
    if unsafe { cbm_pipeline_frozen_checkpoint(frozen) } != 0 {
        return ERROR;
    }
    if file.path.is_empty() {
        return 0;
    }
    if file.path.to_bytes().starts_with(VIRTUAL_PREFIX) {
        return ERROR;
    }
    if rows.seen.contains(file.path) {
        return 0;
    }
    // SAFETY: as the caller promises.
    unsafe {
        let digest = file.full.and_then(|full| hash_input(full, frozen));
        add_hashed(rows, project, file, digest)
    }
}

/// Adds the row of one file. `frozen` is null or a build that can be cancelled.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_manifest_add_file(
    rows: *mut c_void,
    project: *const c_char,
    path: *const c_char,
    full: *const c_char,
    frozen: *mut c_void,
) -> c_int {
    // SAFETY: C lends the collector, the texts and the build for this call.
    unsafe {
        let file = Input::new(path, full);
        add_file(&mut *rows.cast::<Manifest>(), project, &file, frozen)
    }
}

/// Adds the rows of the files in their order, up to the first error.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_manifest_add_files(
    rows: *mut c_void,
    project: *const c_char,
    files: *const FileInfo,
    count: c_int,
    workers: c_int,
) -> c_int {
    // SAFETY: C lends the collector and `count` files for this call.
    let (rows, files) = unsafe {
        let files: Vec<_> = (0..count)
            .map(|index| {
                let mut full = ptr::null();
                let path = cbm_pkgmap_file_at(files, index, &mut full);
                Input::new(path, full)
            })
            .collect();
        (&mut *rows.cast::<Manifest>(), files)
    };
    let workers = usize::try_from(workers).unwrap_or(0);
    let first_error = |status: &c_int| *status != 0;
    if files.len() < PARALLEL_MIN_FILES || workers < 2 {
        return files
            .iter()
            // SAFETY: C lends the text, and there is no frozen build.
            .map(|file| unsafe {
                add_file(rows, project, file, ptr::null_mut())
            })
            .find(first_error)
            .unwrap_or(0);
    }
    let digests = in_parallel(files.len(), workers, |index| {
        let file = &files[index];
        let full = file.full.filter(|_| !file.path.is_empty())?;
        // SAFETY: there is no frozen build.
        unsafe { hash_input(full, ptr::null_mut()) }
    });
    files
        .iter()
        .zip(digests)
        .filter(|(file, _)| !file.path.is_empty())
        // SAFETY: C lends the text.
        .map(|(file, digest)| unsafe { add_hashed(rows, project, file, digest) })
        .find(first_error)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::in_parallel;

    #[test]
    fn results_have_the_order_of_the_indexes() {
        for workers in [0, 1, 2, 7, 200] {
            for count in [0, 1, 63, 1000] {
                let found = in_parallel(count, workers, |index| index * 3);
                let expected: Vec<_> = (0..count).map(|i| i * 3).collect();
                assert_eq!(found, expected, "{count} on {workers}");
            }
        }
    }
}
