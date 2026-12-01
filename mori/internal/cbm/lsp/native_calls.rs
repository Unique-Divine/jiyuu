//! Resolved call records and arrays shared with C through cbm.h.

use std::ffi::c_char;
#[cfg(feature = "native-engine-abi")]
use std::ffi::c_int;

use crate::resolver::SourceSite;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NativeCall {
    pub(crate) caller: *const c_char,
    pub(crate) callee: *const c_char,
    pub(crate) strategy: *const c_char,
    pub(crate) confidence: f32,
    pub(crate) reason: *const c_char,
    pub(crate) kind: u32,
    pub(crate) site: SourceSite,
    pub(crate) signature: *const c_char,
}

#[cfg(feature = "native-engine-abi")]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct CallArray {
    pub items: *mut NativeCall,
    pub count: c_int,
    pub cap: c_int,
}
