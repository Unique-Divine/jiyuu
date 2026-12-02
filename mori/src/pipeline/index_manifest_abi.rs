use std::ffi::{c_char, c_int};

/// Layout of `cbm_file_hash_t` in `store.h`.
#[repr(C)]
pub(crate) struct FileHash {
    pub(super) project: *const c_char,
    pub(super) relative_path: *const c_char,
    pub(super) sha256: *const c_char,
    pub(super) mtime_ns: i64,
    pub(super) size: i64,
}

unsafe extern "C" {
    pub(crate) fn cbm_pipeline_free_semantic_manifest(
        rows: *mut FileHash,
        count: c_int,
    );
}
