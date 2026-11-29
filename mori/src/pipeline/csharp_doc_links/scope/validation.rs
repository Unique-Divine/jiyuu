//! Check stored scope records and classify scope changes for incremental indexing.

use super::super::{RemovedName, mori_cs_doclink_scope_delta};
use super::files::{ScopeRead, cbm_msb_is_project_scope};
use super::rejected::mori_cs_doclink_scope_marked_rejected;
use super::transactions::Transaction;
use std::ffi::{CStr, c_char, c_int, c_void};

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_scope_accepts(
    scope: *const c_char,
    check: unsafe extern "C" fn(*const c_char) -> c_int,
) -> c_int {
    // SAFETY: A scope is NULL or borrows the stored, NUL-terminated input.
    if scope.is_null()
        || unsafe {
            cbm_msb_is_project_scope(scope)
                || mori_cs_doclink_scope_marked_rejected(scope)
        }
    {
        return 1;
    }
    unsafe { check(scope) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_validate_scope(
    scope: *const c_char,
    index: *mut c_void,
    transaction: *const Transaction,
    oom: *const bool,
    allocate: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
) -> c_int {
    // SAFETY: The checker owns a scratch scope index and has validated the input pointer.
    let (scope, transaction) = unsafe { (CStr::from_ptr(scope), &*transaction) };
    transaction.begin();
    let mut work = ScopeRead {
        index,
        transaction,
        allocate,
        test: false,
    };
    let parsed = work.read(scope).is_some();
    if unsafe { *oom } {
        -1
    } else {
        c_int::from(parsed)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_incremental_delta(
    stored: *const c_char,
    fresh: *const c_char,
    removed: Option<RemovedName>,
    data: *mut c_void,
) -> c_int {
    // SAFETY: The incremental dispatcher checks both stored scope pointers.
    let isolated = unsafe {
        cbm_msb_is_project_scope(stored)
            || cbm_msb_is_project_scope(fresh)
            || mori_cs_doclink_scope_marked_rejected(stored)
            || mori_cs_doclink_scope_marked_rejected(fresh)
    };
    unsafe {
        mori_cs_doclink_scope_delta(stored, fresh, isolated, removed, data)
    }
}
