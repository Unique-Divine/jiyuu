use std::ffi::{c_char, c_int};

/// Layout of `cbm_file_hash_t` in `store.h`.
#[repr(C)]
pub(crate) struct FileHash {
    pub(crate) project: *const c_char,
    pub(crate) relative_path: *const c_char,
    pub(crate) sha256: *const c_char,
    pub(crate) mtime_ns: i64,
    pub(crate) size: i64,
}

unsafe extern "C" {
    pub(crate) fn cbm_pipeline_free_semantic_manifest(
        rows: *mut FileHash,
        count: c_int,
    );
}
