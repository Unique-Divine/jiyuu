//! Replace Rust type parameters in the shapes the resolver traverses.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::ptr::null;

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_pointer, cbm_type_slice};
use crate::rust_rustdoc::cbm_type_reference;
use crate::rust_statement::{REFERENCE, TEMPLATE, cbm_rust_type_view};
use crate::ts_type_text::ffi::{cbm_type_template, cbm_type_tuple};

type Name = *const c_char;

const POINTER: c_uint = 2;
const SLICE: c_uint = 3;
const TUPLE: c_uint = 10;
const TYPE_PARAM: c_uint = 11;
const MAX_ELEMENTS: usize = 16;

struct Substitution {
    arena: *mut c_void,
    params: *const Name,
    args: *const Type,
}

impl Substitution {
    /// # Safety
    /// The C type, parameter names, and parallel arguments must stay live.
    unsafe fn apply(&self, ty: Type) -> Type {
        if ty.is_null() {
            return ty;
        }
        // SAFETY: The native type view borrows fields from this live type.
        unsafe {
            let view = cbm_rust_type_view(ty);
            match view.kind {
                TYPE_PARAM => {
                    if view.name.is_null() {
                        return ty;
                    }
                    let name = CStr::from_ptr(view.name);
                    for index in 0.. {
                        let param = *self.params.add(index);
                        if param.is_null() {
                            break;
                        }
                        if CStr::from_ptr(param) == name {
                            return *self.args.add(index);
                        }
                    }
                    ty
                }
                REFERENCE => {
                    cbm_type_reference(self.arena, self.apply(view.inner))
                }
                POINTER => cbm_type_pointer(self.arena, self.apply(view.inner)),
                SLICE => cbm_type_slice(self.arena, self.apply(view.inner)),
                TEMPLATE | TUPLE => {
                    let mut elements: [Type; MAX_ELEMENTS] =
                        [null(); MAX_ELEMENTS];
                    let count = (view.count.max(0) as usize).min(elements.len());
                    for (index, element) in
                        elements[..count].iter_mut().enumerate()
                    {
                        *element = self.apply(*view.children.add(index));
                    }
                    ffi_output::written(elements.as_ptr(), count);
                    if view.kind == TEMPLATE {
                        cbm_type_template(
                            self.arena,
                            view.name,
                            elements.as_ptr(),
                            count as c_int,
                        )
                    } else {
                        cbm_type_tuple(
                            self.arena,
                            elements.as_ptr(),
                            count as c_int,
                        )
                    }
                }
                _ => ty,
            }
        }
    }
}

/// # Safety
/// The type is live, the parameter names are terminated, and the argument
/// array has one element per parameter. The arena owns any rebuilt types.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_substitute_type(
    arena: *mut c_void,
    ty: Type,
    params: *const Name,
    args: *const Type,
) -> Type {
    if ty.is_null() || params.is_null() || args.is_null() {
        return ty;
    }
    // SAFETY: The caller lends the complete parameter environment and type.
    unsafe {
        Substitution {
            arena,
            params,
            args,
        }
        .apply(ty)
    }
}
