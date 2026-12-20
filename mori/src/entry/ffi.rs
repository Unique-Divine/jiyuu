//! Native process entry adapters.

use std::ffi::{CStr, c_char};
use std::io::{self, Write};

use super::help;

struct Stream(*mut libc::FILE);

impl Write for Stream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        crate::ffi_output::bytes(bytes);
        // SAFETY: the native entry supplies an open output stream.
        let count = unsafe {
            libc::fwrite(bytes.as_ptr().cast(), 1, bytes.len(), self.0)
        };
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        // SAFETY: the native entry supplies an open output stream.
        if unsafe { libc::fflush(self.0) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_print_help(
    version: *const c_char,
    tools: *const c_char,
    out: *mut libc::FILE,
) {
    if version.is_null() || out.is_null() {
        return;
    }
    // SAFETY: C supplies a NUL-terminated version and, when available,
    // a live NUL-terminated registry listing.
    let version = unsafe { CStr::from_ptr(version) };
    let listing = if tools.is_null() {
        None
    } else {
        // SAFETY: C keeps the registry string live until this call returns.
        Some(unsafe { CStr::from_ptr(tools) }.to_bytes())
    };
    help::print_help(Stream(out), version.to_bytes(), listing);
}

unsafe extern "C" {
    fn cbm_workspace_cache_dir() -> *const c_char;
    fn cbm_workspace_home_dir() -> *const c_char;
    fn cbm_workspace_grant_list(
        cache: *const c_char,
        out: *mut c_char,
        size: usize,
    ) -> bool;
    fn cbm_workspace_grant_add(
        cache: *const c_char,
        home: *const c_char,
        path: *const c_char,
        sensitive: bool,
        broad: bool,
        err: *mut c_char,
        size: usize,
    ) -> bool;
    fn cbm_workspace_manifest_approve(
        cache: *const c_char,
        home: *const c_char,
        path: *const c_char,
        err: *mut c_char,
        size: usize,
    ) -> bool;
    fn cbm_canonical_path(
        path: *const c_char,
        out: *mut c_char,
        size: usize,
    ) -> libc::c_int;
    fn cbm_is_dir(path: *const c_char) -> bool;
}

// Keep the native workspace policy in charge of enrollment and refusals.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_allow_root(
    argc: libc::c_int,
    argv: *const *const c_char,
    out: *mut libc::FILE,
    err: *mut libc::FILE,
) -> libc::c_int {
    if argc < 0 || (argc > 0 && argv.is_null()) || out.is_null() || err.is_null()
    {
        return 1;
    }
    let (mut out, mut err) = (Stream(out), Stream(err));
    let slots = if argc == 0 {
        &[]
    } else {
        // SAFETY: the command dispatcher supplies argc initialized argv slots.
        unsafe { std::slice::from_raw_parts(argv, argc as usize) }
    };
    if slots.iter().any(|arg| arg.is_null()) {
        return 1;
    }
    // SAFETY: the native dispatcher supplies NUL-terminated strings.
    let args = slots.iter().map(|&arg| unsafe { CStr::from_ptr(arg) });
    let Some(options) = super::allow_root::parse(args, &mut err) else {
        return 1;
    };
    // SAFETY: the native resolver returns a stable C string or NULL.
    let cache = unsafe { cbm_workspace_cache_dir() };
    // SAFETY: a non-null cache pointer references a NUL-terminated string.
    if cache.is_null() || unsafe { *cache == 0 } {
        let _ = err.write_all(b"error: cache directory could not be resolved\n");
        return 1;
    }
    if options.list_only || options.path.is_none() {
        let mut listing = [0u8; 8192];
        // SAFETY: the output buffer is writable and the cache string is valid.
        if unsafe {
            cbm_workspace_grant_list(
                cache,
                listing.as_mut_ptr().cast(),
                listing.len(),
            )
        } {
            let _ = out.write_all(b"allowed roots:\n");
            let _ = out.write_all(c_bytes(&listing));
        } else {
            let _ = out.write_all("no allowed roots recorded — indexing is unconfined apart from the always-refused roots (see docs/CONFIGURATION.md)\n".as_bytes());
        }
        if !options.list_only {
            let _ = err.write_all(b"usage: mori allow-root [--approve-sensitive | --approve-broad] <path>\n       mori allow-root --approve-manifest <project>\n       mori allow-root --list\n");
            return 1;
        }
        return 0;
    }
    let Some(path) = options.path else { return 1 };
    let mut canonical = [0u8; 1024];
    // SAFETY: both the input path and writable output buffer meet the native contract.
    if unsafe {
        cbm_canonical_path(
            path.as_ptr(),
            canonical.as_mut_ptr().cast(),
            canonical.len(),
        )
    } == 0
    {
        path_message(&mut err, b"error: cannot resolve path: ", path.to_bytes());
        return 1;
    }
    let canonical_ptr = canonical.as_ptr().cast();
    // SAFETY: successful canonicalization wrote a NUL-terminated path.
    if !options.approve_manifest && !unsafe { cbm_is_dir(canonical_ptr) } {
        path_message(&mut err, b"error: not a directory: ", c_bytes(&canonical));
        return 1;
    }
    let mut reason = [0u8; 1024];
    // SAFETY: native resolvers and policy functions accept these live strings
    // and writable error storage. The policy validates the supplied approval.
    let approved = unsafe {
        let home = cbm_workspace_home_dir();
        if options.approve_manifest {
            cbm_workspace_manifest_approve(
                cache,
                home,
                canonical_ptr,
                reason.as_mut_ptr().cast(),
                reason.len(),
            )
        } else {
            cbm_workspace_grant_add(
                cache,
                home,
                canonical_ptr,
                options.approve_sensitive,
                options.approve_broad,
                reason.as_mut_ptr().cast(),
                reason.len(),
            )
        }
    };
    if !approved {
        let reason = c_bytes(&reason);
        let fallback = if options.approve_manifest {
            b"manifest not approvable".as_slice()
        } else {
            b"not an allowable root"
        };
        path_message(
            &mut err,
            b"refused: ",
            if reason.is_empty() { fallback } else { reason },
        );
        return 1;
    }
    if options.approve_manifest {
        path_message(&mut out, b"manifest approved for ", c_bytes(&canonical));
        let _ = out.write_all(b"note: editing .cbmpathwhitelist lapses this approval and it must be granted again.\n");
    } else {
        path_message(&mut out, b"allowed root recorded: ", c_bytes(&canonical));
        let _ = out.write_all(b"note: with at least one root recorded, indexing is now confined to the recorded roots.\n");
    }
    0
}

fn c_bytes(buffer: &[u8]) -> &[u8] {
    CStr::from_bytes_until_nul(buffer).map_or(&[], CStr::to_bytes)
}

fn path_message(mut stream: impl Write, prefix: &[u8], path: &[u8]) {
    let _ = stream.write_all(prefix);
    let _ = stream.write_all(path);
    let _ = stream.write_all(b"\n");
}
