//! Shared scalar registrations for read-write and query connections.
use crate::{ffi_output::c_str, store_handle as core, store_rows::Text};
use rusqlite::ffi::*;
use std::{
    ffi::{CStr, c_void},
    ptr::null_mut,
    slice,
};
type Ptr = *mut c_void;
type Args = *mut *mut sqlite3_value;
type Context = *mut sqlite3_context;
type Scalar = unsafe extern "C" fn(Context, i32, Args);
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_regcomp(p: Ptr, pattern: Text, flags: i32) -> i32;
    fn cbm_regfree(p: Ptr);
    fn cbm_regexec(p: Ptr, text: Text, n: i32, matches: Ptr, flags: i32) -> i32;
}
unsafe extern "C" fn authorize(
    _: Ptr,
    action: i32,
    _: Text,
    _: Text,
    _: Text,
    _: Text,
) -> i32 {
    match action {
        SQLITE_ATTACH | SQLITE_DETACH => SQLITE_DENY,
        _ => SQLITE_OK,
    }
}
unsafe extern "C" fn split(ctx: Context, _: i32, args: Args) {
    // SAFETY: SQLite supplies one value and copies the result before return.
    unsafe {
        let p = sqlite3_value_text(*args);
        let input = if p.is_null() {
            &[][..]
        } else {
            CStr::from_ptr(p.cast()).to_bytes()
        };
        let v = core::split(input);
        sqlite3_result_text(
            ctx,
            v.as_ptr().cast(),
            v.len() as i32,
            SQLITE_TRANSIENT(),
        );
    }
}
unsafe extern "C" fn cosine(ctx: Context, _: i32, args: Args) {
    // SAFETY: SQLite supplies two values and retains the blobs until return.
    unsafe {
        let bytes = |p| {
            if sqlite3_value_type(p) != SQLITE_BLOB {
                return &[][..];
            }
            let n = sqlite3_value_bytes(p);
            let data = sqlite3_value_blob(p);
            if n <= 0 || data.is_null() {
                return &[][..];
            }
            slice::from_raw_parts(data.cast::<i8>(), n as usize)
        };
        sqlite3_result_double(
            ctx,
            core::cosine(bytes(*args), bytes(*args.add(1))),
        );
    }
}
unsafe extern "C" fn destroy(p: Ptr) {
    // SAFETY: SQLite returns one successful compat_regex compilation.
    unsafe {
        cbm_regfree(p);
        libc::free(p)
    }
}
unsafe extern "C" fn regexp(ctx: Context, _: i32, args: Args) {
    // SAFETY: SQLite lends two terminated text values and any cached pattern.
    // Transfer a fresh pattern only after use, since set_auxdata may destroy it.
    unsafe {
        let pattern: Text = sqlite3_value_text(*args).cast();
        let text: Text = sqlite3_value_text(*args.add(1)).cast();
        if pattern.is_null() || text.is_null() {
            sqlite3_result_int(ctx, 0);
            return;
        }
        let mut p = sqlite3_get_auxdata(ctx, 0);
        let fresh = p.is_null();
        if fresh {
            p = libc::malloc(256);
            if p.is_null() {
                sqlite3_result_error_nomem(ctx);
                return;
            }
            let flags = if sqlite3_user_data(ctx).is_null() {
                5
            } else {
                7
            };
            let rc = cbm_regcomp(p, pattern, flags);
            if rc != 0 {
                libc::free(p);
                let msg = if rc == 100 {
                    c"regex pattern too large to compile: reduce nested {m,n} repetition or alternation"
                } else {
                    c"invalid regex"
                };
                sqlite3_result_error(ctx, c_str(msg), -1);
                return;
            }
        }
        sqlite3_result_int(
            ctx,
            i32::from(cbm_regexec(p, text, 0, null_mut(), 0) == 0),
        );
        if fresh {
            sqlite3_set_auxdata(ctx, 0, p, Some(destroy))
        }
    }
}
pub unsafe fn register(db: *mut sqlite3) {
    // SAFETY: All callbacks have static lifetime. The user data is just a flag.
    unsafe {
        sqlite3_set_authorizer(db, Some(authorize), null_mut());
        for (name, n, f) in [
            (c"regexp", 2, regexp as Scalar),
            (c"iregexp", 2, regexp),
            (c"cbm_cosine_i8", 2, cosine),
            (c"cbm_camel_split", 1, split),
        ] {
            let flag = if name == c"iregexp" {
                std::ptr::dangling_mut()
            } else {
                null_mut()
            };
            sqlite3_create_function_v2(
                db,
                c_str(name),
                n,
                SQLITE_UTF8 | SQLITE_DETERMINISTIC,
                flag,
                Some(f),
                None,
                None,
                None,
            );
        }
    }
}
