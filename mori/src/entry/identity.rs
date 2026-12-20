//! Resolve the executable and admit a build to its canonical cache namespace.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};

const PATH_CAP: usize = 4096;
const FINGERPRINT_CAP: usize = 65;

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct BuildIdentity {
    pub(super) semantic_version: *const c_char,
    pub(super) build_fingerprint: *const c_char,
    cache_fingerprint: *const c_char,
    protocol_abi: u32,
    store_abi: u32,
    feature_abi: u32,
}

#[repr(C)]
enum Status {
    Ok = 0,
    InvalidOutput,
    ProcessFingerprint,
    CacheResolve,
    CacheCanonicalize,
    CachePrivate,
    CacheEnvironment,
}

unsafe extern "C" {
    fn cbm_http_server_resolve_binary_path(
        argv0: *const c_char,
        out: *mut c_char,
        size: usize,
    ) -> bool;
    fn cbm_canonical_path(
        path: *const c_char,
        out: *mut c_char,
        size: usize,
    ) -> c_int;
    fn cbm_index_supervisor_capture_build_fingerprint() -> bool;
    fn cbm_index_supervisor_build_fingerprint() -> *const c_char;
    fn cbm_resolve_cache_dir() -> *const c_char;
    fn cbm_mkdir_p_ex(path: *const c_char, mode: c_int, policy: c_uint) -> bool;
    fn cbm_is_dir(path: *const c_char) -> bool;
    fn cbm_normalize_path_sep(path: *mut c_char) -> *mut c_char;
    fn cbm_daemon_ipc_private_directory_secure(path: *const c_char) -> bool;
    fn cbm_daemon_ipc_warn_if_network_cache_root(path: *const c_char) -> bool;
    fn cbm_sha256_hex(data: *const c_void, len: usize, out: *mut c_char);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_resolve_executable(
    argv0: *const c_char,
    out: *mut c_char,
) -> bool {
    if out.is_null() {
        return false;
    }
    let mut resolved = [0u8; PATH_CAP];
    // SAFETY: C provides argv0 and an output buffer of PATH_CAP bytes;
    // the resolver fills a local buffer before canonicalization.
    unsafe {
        cbm_http_server_resolve_binary_path(
            argv0,
            resolved.as_mut_ptr().cast(),
            resolved.len(),
        ) && cbm_canonical_path(resolved.as_ptr().cast(), out, PATH_CAP) != 0
    }
}

#[unsafe(no_mangle)]
extern "C" fn cbm_rust_build_identity_status_name(
    status: c_int,
) -> *const c_char {
    match status {
        0 => c"ok",
        1 => c"identity-output",
        2 => c"process-fingerprint",
        3 => c"cache-resolve",
        4 => c"cache-canonicalize",
        5 => c"cache-private",
        6 => c"cache-environment",
        _ => c"identity-unknown",
    }
    .as_ptr()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_build_identity(
    identity: *mut BuildIdentity,
    version: *const c_char,
    protocol_abi: u32,
    cache_fingerprint: *mut c_char,
    setenv: unsafe extern "C" fn(*const c_char, *const c_char, c_int) -> c_int,
) -> Status {
    if identity.is_null() || version.is_null() || cache_fingerprint.is_null() {
        return Status::InvalidOutput;
    }
    // SAFETY: this runs during process entry. Native helpers own the
    // process-wide fingerprint and cache strings; all local buffers are live.
    unsafe {
        if !cbm_index_supervisor_capture_build_fingerprint() {
            return Status::ProcessFingerprint;
        }
        let fingerprint = cbm_index_supervisor_build_fingerprint();
        if fingerprint.is_null() {
            return Status::ProcessFingerprint;
        }
        let cache = cbm_resolve_cache_dir();
        if cache.is_null() || *cache == 0 {
            return Status::CacheResolve;
        }
        let mut canonical = [0u8; PATH_CAP];
        let mut ready = cbm_canonical_path(
            cache,
            canonical.as_mut_ptr().cast(),
            canonical.len(),
        ) != 0;
        // Follow existing aliases by resolving first. Creation accepts only
        // the native owned-component policy.
        if !ready && cbm_mkdir_p_ex(cache, 0o700, 1) {
            ready = cbm_canonical_path(
                cache,
                canonical.as_mut_ptr().cast(),
                canonical.len(),
            ) != 0;
        }
        let path = canonical.as_mut_ptr().cast();
        if !ready || !cbm_is_dir(path) {
            return Status::CacheCanonicalize;
        }
        cbm_normalize_path_sep(path);
        if !cbm_daemon_ipc_private_directory_secure(path) {
            return Status::CachePrivate;
        }
        cbm_daemon_ipc_warn_if_network_cache_root(path);
        // Every cache consumer must see the canonical path used for cohort admission.
        if setenv(c"CBM_CACHE_DIR".as_ptr(), path, 1) != 0 {
            return Status::CacheEnvironment;
        }
        let len = CStr::from_ptr(path).to_bytes().len();
        cbm_sha256_hex(path.cast(), len, cache_fingerprint);
        crate::ffi_output::written(cache_fingerprint, FINGERPRINT_CAP);
        crate::ffi_output::write(
            identity,
            BuildIdentity {
                semantic_version: version,
                build_fingerprint: fingerprint,
                cache_fingerprint,
                protocol_abi,
                store_abi: 1,
                feature_abi: 1,
            },
        );
        Status::Ok
    }
}
