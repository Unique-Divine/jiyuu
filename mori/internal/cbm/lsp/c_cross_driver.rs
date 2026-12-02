//! C-family cross-file driver policy. Native callbacks lend context and registry storage.

use std::ffi::{c_uint, c_void};

use crate::ffi_output::write;
use crate::native_parser::{RawTree, ts_tree_delete};

const COMPLETE: c_uint = 0;

#[repr(C)]
struct CrossDriver {
    native: *mut c_void,
    cached: *mut RawTree,
    status: *mut c_uint,
    has_owners: bool,
    raw_source: bool,
    valid_input: bool,
    private_registry: bool,
    owners_match: unsafe extern "C" fn(*const c_void) -> bool,
    prepare_private: unsafe extern "C" fn(*mut c_void),
    parse: unsafe extern "C" fn(*const c_void) -> *mut RawTree,
    walk: unsafe extern "C" fn(*mut c_void, *const RawTree),
    status_and_completion:
        unsafe extern "C" fn(*const c_void, *mut c_uint) -> bool,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_run_cross_driver(driver: &CrossDriver) -> bool {
    // SAFETY: C lends the native context and a writable status slot for the
    // call. The cache is borrowed. Only a fresh tree belongs to this driver.
    unsafe {
        write(driver.status, COMPLETE);
        if (driver.has_owners && !driver.raw_source)
            || !(driver.owners_match)(driver.native)
            || !driver.valid_input
        {
            return false;
        }

        if driver.private_registry {
            (driver.prepare_private)(driver.native);
        }

        let owns_tree = driver.has_owners || driver.cached.is_null();
        let tree = if owns_tree {
            (driver.parse)(driver.native)
        } else {
            driver.cached
        };
        if tree.is_null() {
            return false;
        }

        (driver.walk)(driver.native, tree);
        if owns_tree {
            ts_tree_delete(tree);
        }
        (driver.status_and_completion)(driver.native, driver.status)
    }
}
