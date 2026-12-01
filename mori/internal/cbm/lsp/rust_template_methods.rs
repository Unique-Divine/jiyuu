//! Infer return types for collection methods recognized by the Rust resolver.

use std::ffi::{CStr, c_char, c_void};
use std::ptr::null;
use std::slice;

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_builtin, cbm_type_slice};
use crate::rust_rustdoc::cbm_type_reference;
use crate::rust_statement::{TEMPLATE, cbm_rust_type_view};
use crate::ts_type_text::ffi::{cbm_type_template, cbm_type_tuple};

struct Collection<'a> {
    arena: *mut c_void,
    base: Type,
    name: &'a [u8],
    args: &'a [Type],
}

impl Collection<'_> {
    fn name_contains(&self, part: &[u8]) -> bool {
        self.name.windows(part.len()).any(|span| span == part)
    }

    /// # Safety
    /// The arena and every type argument must belong to the current resolver.
    unsafe fn template(&self, name: &CStr, args: &[Type]) -> Type {
        // SAFETY: The native constructor copies the supplied array immediately.
        unsafe {
            ffi_output::written(args.as_ptr(), args.len());
            let items = if args.is_empty() {
                null()
            } else {
                args.as_ptr()
            };
            cbm_type_template(
                self.arena,
                ffi_output::c_str(name),
                items,
                args.len() as i32,
            )
        }
    }

    /// # Safety
    /// The arena and every type argument must belong to the current resolver.
    unsafe fn optional(&self, element: Type) -> Type {
        // SAFETY: The native constructor copies this one argument immediately.
        unsafe { self.template(c"core.option.Option", &[element]) }
    }

    /// # Safety
    /// The arena and every type argument must belong to the current resolver.
    unsafe fn iterator(&self, element: Option<Type>) -> Type {
        // SAFETY: The native constructor copies this optional argument immediately.
        unsafe { self.template(c"core.iter.Iterator", element.as_slice()) }
    }

    /// # Safety
    /// The arena and every type argument must belong to the current resolver.
    unsafe fn pair_iterator(&self, first: Type, second: Type) -> Type {
        // SAFETY: The constructors copy the populated arrays before they drop.
        unsafe {
            let pair = [first, second];
            ffi_output::written(pair.as_ptr(), pair.len());
            let tuple = cbm_type_tuple(self.arena, pair.as_ptr(), 2);
            self.iterator(Some(tuple))
        }
    }

    /// # Safety
    /// The caller lends a live collection and its arena-owned arguments.
    unsafe fn method(&self, name: &[u8]) -> Option<Type> {
        // SAFETY: Every constructor copies its temporary argument arrays.
        unsafe {
            let first = self.args.first().copied();
            let second = self.args.get(1).copied();
            let builtin =
                |name| cbm_type_builtin(self.arena, ffi_output::c_str(name));

            if self.name_contains(b"Vec")
                || self.name_contains(b"HashSet")
                || self.name_contains(b"BTreeSet")
            {
                let ty = match name {
                    b"iter" | b"iter_mut" | b"into_iter" | b"drain" => {
                        Some(self.iterator(first))
                    }
                    b"remove" | b"swap_remove" => first,
                    b"len" | b"capacity" => Some(builtin(c"usize")),
                    b"is_empty" | b"contains" => Some(builtin(c"bool")),
                    b"first" | b"last" | b"get" | b"pop" => {
                        first.map(|arg| self.optional(arg))
                    }
                    b"as_slice" => first.map(|arg| {
                        cbm_type_reference(
                            self.arena,
                            cbm_type_slice(self.arena, arg),
                        )
                    }),
                    _ => None,
                };
                if ty.is_some() {
                    return ty;
                }
            }

            if self.name_contains(b"Option") {
                let ty = match name {
                    b"unwrap" | b"expect" | b"unwrap_or"
                    | b"unwrap_or_default" | b"unwrap_or_else" => first,
                    b"is_some" | b"is_none" => Some(builtin(c"bool")),
                    b"as_ref" => first.map(|arg| {
                        self.optional(cbm_type_reference(self.arena, arg))
                    }),
                    _ => None,
                };
                if ty.is_some() {
                    return ty;
                }
            }

            if self.name_contains(b"Result") {
                let ty = match name {
                    b"unwrap" | b"expect" | b"unwrap_or" => first,
                    b"ok" => first.map(|arg| self.optional(arg)),
                    b"err" => second.map(|arg| self.optional(arg)),
                    b"is_ok" | b"is_err" => Some(builtin(c"bool")),
                    _ => None,
                };
                if ty.is_some() {
                    return ty;
                }
            }

            if self.name_contains(b"Iterator") {
                let ty = match name {
                    b"collect" if first.is_some() => {
                        Some(self.template(c"alloc.vec.Vec", self.args))
                    }
                    b"count" | b"len" => Some(builtin(c"usize")),
                    b"next" | b"last" | b"nth" | b"find" | b"max" | b"min"
                    | b"max_by" | b"min_by" => {
                        first.map(|arg| self.optional(arg))
                    }
                    b"filter" | b"take" | b"skip" | b"rev" | b"cloned"
                    | b"copied" | b"step_by" | b"fuse" | b"peekable"
                    | b"by_ref" | b"take_while" | b"skip_while" | b"inspect" => {
                        Some(self.base)
                    }
                    b"sum" | b"product" | b"fold" | b"reduce" => first,
                    b"any" | b"all" => Some(builtin(c"bool")),
                    b"position" => Some(self.optional(builtin(c"usize"))),
                    b"enumerate" => first
                        .map(|arg| self.pair_iterator(builtin(c"usize"), arg)),
                    _ => None,
                };
                if ty.is_some() {
                    return ty;
                }
            }

            if self.name_contains(b"HashMap") || self.name_contains(b"BTreeMap")
            {
                return match name {
                    b"len" => Some(builtin(c"usize")),
                    b"is_empty" | b"contains_key" => Some(builtin(c"bool")),
                    b"get" | b"get_mut" | b"remove" => {
                        second.map(|arg| self.optional(arg))
                    }
                    b"iter" | b"iter_mut" => first
                        .zip(second)
                        .map(|(key, value)| self.pair_iterator(key, value)),
                    b"keys" => first.map(|arg| self.iterator(Some(arg))),
                    b"values" => second.map(|arg| self.iterator(Some(arg))),
                    _ => None,
                };
            }
            None
        }
    }
}

/// # Safety
/// The receiver and method must stay live in the current arena or registry.
pub(super) unsafe fn infer(
    arena: *mut c_void,
    receiver: Type,
    method: *const c_char,
) -> Option<Type> {
    // SAFETY: The type view borrows the live receiver's name and arguments.
    unsafe {
        let view = cbm_rust_type_view(receiver);
        if view.kind != TEMPLATE || view.name.is_null() || method.is_null() {
            return None;
        }
        let args = if view.count > 0 && !view.children.is_null() {
            slice::from_raw_parts(view.children, view.count as usize)
        } else {
            &[]
        };
        Collection {
            arena,
            base: receiver,
            name: CStr::from_ptr(view.name).to_bytes(),
            args,
        }
        .method(CStr::from_ptr(method).to_bytes())
    }
}
