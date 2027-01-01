//! The order in which an update puts stored and new definitions together.

use std::collections::HashMap;

/// The files whose definitions come next, as positions in `parts`. Each part is
/// a file with its number of definitions. `files` is the order of a full build:
/// where two files define one name, or a method comes before its type, the
/// first one counts. A file that is not in `files` comes last. If a path has two
/// parts, the later one takes its place in the order, and the other comes last.
fn definition_order(files: &[&[u8]], parts: &[(&[u8], usize)]) -> Vec<usize> {
    let by_path: HashMap<_, _> = parts
        .iter()
        .enumerate()
        .map(|(at, (path, _))| (*path, at))
        .collect();
    let mut left: Vec<_> = parts.iter().map(|(_, count)| *count > 0).collect();
    files
        .iter()
        .filter_map(|path| by_path.get(path).copied())
        .chain(0..parts.len())
        .filter(|&at| std::mem::take(&mut left[at]))
        .collect()
}

#[cfg(feature = "native-engine-abi")]
pub(crate) use ffi::FileDefs;

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::definition_order;
    use crate::delta_rows_ffi::bytes;
    use crate::name_users::{FileInfo, list};
    use std::ffi::{c_char, c_int, c_void};

    /// `closure_file_defs_t`.
    #[repr(C)]
    pub(crate) struct FileDefs {
        pub(crate) path: *const c_char,
        pub(crate) defs: *const c_void,
        pub(crate) count: c_int,
    }

    /// Puts the order into `order` and returns its length.
    ///
    /// # Safety
    /// The caller lends both lists, and `order` has room for `part_count`.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_definition_order(
        files: *const FileInfo,
        file_count: c_int,
        parts: *const FileDefs,
        part_count: c_int,
        order: *mut c_int,
    ) -> c_int {
        // SAFETY: the caller upholds it.
        unsafe {
            let files: Vec<_> = list(files, file_count)
                .iter()
                .map(|file| bytes(file.rel_path))
                .collect();
            let parts: Vec<_> = list(parts, part_count)
                .iter()
                .map(|part| (bytes(part.path), part.count.max(0) as usize))
                .collect();
            let found = definition_order(&files, &parts);
            for (at, &part) in found.iter().enumerate() {
                *order.add(at) = part as c_int;
            }
            found.len() as c_int
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_order_of_a_full_build_counts() {
        let files: [&[u8]; 4] = [b"b", b"new", b"a", b"b"];
        let parts: [(&[u8], usize); 6] = [
            (b"a", 1),
            (b"gone", 2),
            (b"b", 3),
            (b"none", 0),
            (b"new", 1),
            (b"a", 4),
        ];
        // `a` is in both generations: the new one comes in its place.
        assert_eq!(definition_order(&files, &parts), [2, 4, 5, 0, 1]);
        assert_eq!(definition_order(&[], &parts), [0, 1, 2, 4, 5]);
        assert!(definition_order(&files, &[]).is_empty());
    }
}
