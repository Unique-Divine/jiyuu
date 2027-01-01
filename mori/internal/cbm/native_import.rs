//! Shared layout of the C `CBMImport` row.

use std::ffi::{CStr, c_char, c_uint};

#[repr(C)]
pub(crate) struct Import {
    local_name_synthesized: bool,
    pub local_name_from_path: bool,
    pub local_name: *const c_char,
    pub module_path: *const c_char,
    member: *const c_char,
    pub is_default: bool,
    type_checking_only: bool,
    pub kind: c_uint,
}

impl Import {
    pub fn path(&self) -> Option<&[u8]> {
        // SAFETY: C lends a live path for the lifetime of this row.
        (!self.module_path.is_null())
            .then(|| unsafe { CStr::from_ptr(self.module_path).to_bytes() })
    }

    pub fn local(&self) -> Option<&[u8]> {
        // SAFETY: C lends a live local name for the lifetime of this row.
        (!self.local_name.is_null())
            .then(|| unsafe { CStr::from_ptr(self.local_name).to_bytes() })
    }

    /// The exported name that an ES import or `require(…)` takes.
    pub fn member(&self) -> Option<&[u8]> {
        // SAFETY: C lends a live member name for the lifetime of this row.
        (!self.member.is_null())
            .then(|| unsafe { CStr::from_ptr(self.member).to_bytes() })
    }
}
