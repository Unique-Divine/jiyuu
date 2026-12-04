//! The TypeScript resolver's partial structural assignability rules.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::ptr::null;
use std::slice;

use crate::go_eval::native::Type;

const MAX_DEPTH: u32 = 64;
const CACHE_SIZE: usize = 256;

pub(crate) const NAMED: c_uint = 1;
pub(crate) const FUNC: c_uint = 6;
const BUILTIN: c_uint = 9;
pub(crate) const TUPLE: c_uint = 10;
pub(crate) const TYPE_PARAM: c_uint = 11;
pub(crate) const TEMPLATE: c_uint = 14;
pub(crate) const UNION: c_uint = 16;
pub(crate) const INTERSECTION: c_uint = 21;
pub(crate) const LITERAL: c_uint = 22;
pub(crate) const INFER: c_uint = 28;

#[repr(C)]
pub(crate) struct Shape {
    pub(crate) ty: Type,
    pub(crate) kind: c_uint,
    pub(crate) name: *const c_char,
    value: *const c_char,
    pub(crate) children: *const Type,
    pub(crate) count: c_int,
    pub(crate) returns: *const Type,
}

impl Shape {
    pub(crate) fn name(&self) -> Option<&CStr> {
        // SAFETY: The view borrows C strings from the live type arena.
        unsafe { self.name.as_ref().map(|_| CStr::from_ptr(self.name)) }
    }

    pub(crate) fn value(&self) -> Option<&CStr> {
        // SAFETY: The view borrows C strings from the live type arena.
        unsafe { self.value.as_ref().map(|_| CStr::from_ptr(self.value)) }
    }

    pub(crate) fn children(&self) -> &[Type] {
        if self.count <= 0 {
            return &[];
        }
        // SAFETY: Counted native type lists contain at least count pointers.
        unsafe { slice::from_raw_parts(self.children, self.count as usize) }
    }

    pub(crate) fn first_return(&self) -> Type {
        // SAFETY: A native return list is null or has a first type or terminator.
        unsafe { self.returns.as_ref().copied().unwrap_or(null()) }
    }
}

pub(crate) type ViewType = unsafe extern "C" fn(Type) -> Shape;
type EmbeddedTypes =
    unsafe extern "C" fn(*const c_void, *const c_char) -> *const *const c_char;

/// The caller keeps the NULL-terminated list live for the iterator.
pub(crate) unsafe fn terminated<T>(
    mut items: *const *const T,
) -> impl Iterator<Item = *const T> {
    std::iter::from_fn(move || {
        // SAFETY: The caller lends a valid list and a null cursor ends iteration.
        let item = unsafe { items.as_ref().copied()? };
        if item.is_null() {
            items = null();
            return None;
        }
        // SAFETY: The list continues to at least its terminator.
        items = unsafe { items.add(1) };
        Some(item)
    })
}

#[derive(Clone, Copy)]
struct CacheEntry {
    left: Type,
    right: Type,
    result: bool,
}

struct Relater {
    registry: *const c_void,
    view_type: ViewType,
    embedded_types: EmbeddedTypes,
    cache: [CacheEntry; CACHE_SIZE],
}

impl Relater {
    fn class_extends(&self, left: &CStr, right: &CStr, depth: u32) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        if left == right {
            return true;
        }
        // SAFETY: The registry lends a terminated list of parent names until
        // the comparison ends.
        unsafe {
            let names = (self.embedded_types)(self.registry, left.as_ptr());
            terminated(names).any(|parent| {
                self.class_extends(CStr::from_ptr(parent), right, depth + 1)
            })
        }
    }

    fn check(&mut self, left: Type, right: Type, depth: u32) -> bool {
        if depth > MAX_DEPTH || left.is_null() || right.is_null() {
            return false;
        }
        let slot = ((left.addr() >> 4) ^ (right.addr() >> 4)) & (CACHE_SIZE - 1);
        let cached = self.cache[slot];
        if cached.left == left && cached.right == right {
            return cached.result;
        }
        // SAFETY: The resolver lends live types and the view callback unwraps
        // aliases without mutating the arena.
        let (left, right) =
            unsafe { ((self.view_type)(left), (self.view_type)(right)) };
        if left.ty.is_null() || right.ty.is_null() {
            return false;
        }
        if left.kind == BUILTIN
            && left
                .name()
                .is_some_and(|name| matches!(name.to_bytes(), b"any" | b"never"))
        {
            return true;
        }
        if right.kind == BUILTIN
            && right.name().is_some_and(|name| {
                matches!(name.to_bytes(), b"any" | b"unknown")
            })
        {
            return true;
        }
        let result = self.compare(&left, &right, depth + 1);
        self.cache[slot] = CacheEntry {
            left: left.ty,
            right: right.ty,
            result,
        };
        result
    }

    fn compare(&mut self, left: &Shape, right: &Shape, depth: u32) -> bool {
        if left.kind == UNION && !left.children.is_null() {
            return left
                .children()
                .iter()
                .all(|&child| self.check(child, right.ty, depth));
        }
        if right.kind == UNION && !right.children.is_null() {
            return right
                .children()
                .iter()
                .any(|&child| self.check(left.ty, child, depth));
        }
        if left.kind == INTERSECTION && !left.children.is_null() {
            return left
                .children()
                .iter()
                .any(|&child| self.check(child, right.ty, depth));
        }
        if right.kind == INTERSECTION && !right.children.is_null() {
            return right
                .children()
                .iter()
                .all(|&child| self.check(left.ty, child, depth));
        }

        let names_match =
            || left.name().zip(right.name()).is_some_and(|(a, b)| a == b);
        let children_match = |relater: &mut Self| {
            left.count == right.count
                && left
                    .children()
                    .iter()
                    .zip(right.children())
                    .all(|(&a, &b)| relater.check(a, b, depth))
        };
        match (left.kind, right.kind) {
            (NAMED, NAMED) => left
                .name()
                .zip(right.name())
                .is_some_and(|(a, b)| self.class_extends(a, b, 0)),
            (BUILTIN, BUILTIN)
            | (TYPE_PARAM, TYPE_PARAM)
            | (LITERAL, BUILTIN) => names_match(),
            (LITERAL, LITERAL) => {
                names_match()
                    && left
                        .value()
                        .zip(right.value())
                        .is_some_and(|(a, b)| a == b)
            }
            (TUPLE, TUPLE) => children_match(self),
            (TEMPLATE, TEMPLATE) => names_match() && children_match(self),
            (FUNC, FUNC) => {
                let (left_return, right_return) =
                    (left.first_return(), right.first_return());
                if !left_return.is_null()
                    && !right_return.is_null()
                    && !self.check(left_return, right_return, depth)
                {
                    return false;
                }
                // SAFETY: Function parameter lists are null or NULL-terminated
                // and borrow the live registry or arena.
                unsafe {
                    if terminated(left.children).count()
                        > terminated(right.children).count()
                    {
                        return false;
                    }
                    terminated(left.children)
                        .zip(terminated(right.children))
                        .all(|(a, b)| self.check(b, a, depth))
                }
            }
            _ => false,
        }
    }
}

/// # Safety
/// The native registry, types, and everything lent by the adapters must stay
/// live during comparison.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_is_assignable(
    registry: *const c_void,
    left: Type,
    right: Type,
    view_type: ViewType,
    embedded_types: EmbeddedTypes,
) -> bool {
    let mut relater = Relater {
        registry,
        view_type,
        embedded_types,
        cache: [CacheEntry {
            left: null(),
            right: null(),
            result: false,
        }; CACHE_SIZE],
    };
    relater.check(left, right, 0)
}
