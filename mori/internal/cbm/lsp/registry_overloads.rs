//! Rank overloads over the registry's native per-layer candidates.

use std::cmp::Reverse;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::go_eval::native::{
    TYPE_BUILTIN, TYPE_FUNC, TYPE_NAMED, TYPE_POINTER, TYPE_TEMPLATE, Type,
};
use crate::java_access::cbm_type_is_unknown;
use crate::native_type_registry::{RegisteredFunc, TypeRegistry};
use crate::ts_type_text::ffi::mark_written;

const TYPE_REFERENCE: u32 = 12;
const TYPE_RVALUE_REF: u32 = 13;

type Row = *const RegisteredFunc;
pub(super) type Visitor =
    unsafe extern "C" fn(*mut c_void, c_int, Row, Type, c_int) -> bool;

unsafe extern "C" {
    pub(super) fn cbm_registry_visit_overloads(
        registry: *const TypeRegistry,
        receiver: *const c_char,
        key: *const c_char,
        visit: Visitor,
        ctx: *mut c_void,
    );
    pub(super) fn cbm_registry_fallback(
        registry: *const TypeRegistry,
    ) -> *const TypeRegistry;
}

unsafe fn type_qn<'a>(mut ty: Type) -> Option<&'a CStr> {
    // SAFETY: The registry and the caller lend live types and their names.
    unsafe {
        let name = loop {
            let ty_ref = ty.as_ref()?;
            match ty_ref.kind {
                TYPE_POINTER | TYPE_REFERENCE | TYPE_RVALUE_REF => {
                    ty = ty_ref.data.element;
                }
                TYPE_NAMED | TYPE_BUILTIN => break ty_ref.data.name,
                TYPE_TEMPLATE => break ty_ref.data.template.name,
                _ => return None,
            }
        };
        (!name.is_null()).then(|| CStr::from_ptr(name))
    }
}

fn numeric(name: &[u8]) -> bool {
    matches!(
        name,
        b"int"
            | b"long"
            | b"short"
            | b"float"
            | b"double"
            | b"unsigned"
            | b"size_t"
            | b"int8_t"
            | b"int16_t"
            | b"int32_t"
            | b"int64_t"
            | b"uint8_t"
            | b"uint16_t"
            | b"uint32_t"
            | b"uint64_t"
            | b"ptrdiff_t"
    )
}

fn compatible(expected: &[u8], actual: &[u8]) -> bool {
    if actual == b"char"
        && matches!(
            expected,
            b"std.string"
                | b"std.basic_string"
                | b"std.string_view"
                | b"std.basic_string_view"
                | b"absl.string_view"
        )
    {
        return true;
    }
    (numeric(actual) && (numeric(expected) || expected == b"bool"))
        || (actual == b"bool" && numeric(expected))
}

struct Ranking {
    args: *const Type,
    count: c_int,
    best: Option<((c_int, Reverse<c_int>), Row)>,
}

impl Ranking {
    unsafe fn score(&self, signature: Type, min_params: c_int) -> c_int {
        // SAFETY: A FUNC row owns a null-terminated parameter list. For typed
        // calls the caller lends count argument slots, including null slots.
        unsafe {
            let mut params = ptr::null();
            let mut count = -1;
            if let Some(sig) =
                signature.as_ref().filter(|sig| sig.kind == TYPE_FUNC)
            {
                params = sig.data.signature.params;
                count = 0;
                if !params.is_null() {
                    while !(*params.add(count as usize)).is_null() {
                        count += 1;
                    }
                }
            }
            let min = if min_params >= 0 { min_params } else { count };
            let in_range = self.count >= min && self.count <= count;
            if self.args.is_null() {
                return if count == self.count {
                    2
                } else {
                    i32::from(in_range)
                };
            }
            if !in_range {
                return 0;
            }
            let mut score = 50;
            if params.is_null() {
                return score;
            }
            for i in 0..self.count as usize {
                let expected = *params.add(i);
                let actual = *self.args.add(i);
                if expected.is_null()
                    || actual.is_null()
                    || cbm_type_is_unknown(actual)
                {
                    continue;
                }
                if let (Some(expected), Some(actual)) =
                    (type_qn(expected), type_qn(actual))
                {
                    if expected == actual {
                        score += 10;
                    } else if compatible(expected.to_bytes(), actual.to_bytes())
                    {
                        score += 5;
                    }
                }
            }
            score
        }
    }
}

unsafe extern "C" fn rank(
    ctx: *mut c_void,
    index: c_int,
    row: Row,
    signature: Type,
    min_params: c_int,
) -> bool {
    // SAFETY: The synchronous visitor borrows ranking for this registry link.
    let ranking = unsafe { &mut *ctx.cast::<Ranking>() };
    let score = unsafe { ranking.score(signature, min_params) };
    let key = (score, Reverse(index));
    if ranking.best.is_none_or(|(previous, _)| key > previous) {
        ranking.best = Some((key, row));
    }
    ranking.args.is_null() && score == 2
}

unsafe fn select(
    mut registry: *const TypeRegistry,
    receiver: *const c_char,
    key: *const c_char,
    args: *const Type,
    count: c_int,
) -> Row {
    while !registry.is_null() {
        let mut ranking = Ranking {
            args,
            count,
            best: None,
        };
        // SAFETY: The current link, lookup keys, and optional argument list
        // live throughout the synchronous calls.
        unsafe {
            cbm_registry_visit_overloads(
                registry,
                receiver,
                key,
                rank,
                (&raw mut ranking).cast(),
            );
            if let Some((_, row)) = ranking.best {
                return row;
            }
            registry = cbm_registry_fallback(registry);
        }
    }
    ptr::null()
}

pub(super) fn symbol_qn<'a>(
    package: &CStr,
    name: &CStr,
    buf: &'a mut [u8; 512],
) -> Option<&'a CStr> {
    let package = package.to_bytes();
    let name = name.to_bytes_with_nul();
    let end = package.len() + 1 + name.len();
    if end > buf.len() {
        return None;
    }
    buf[..package.len()].copy_from_slice(package);
    buf[package.len()] = b'.';
    buf[package.len() + 1..end].copy_from_slice(name);
    mark_written(&buf[..end]);
    CStr::from_bytes_with_nul(&buf[..end]).ok()
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_registry_rust_method_overload(
    registry: *const TypeRegistry,
    receiver: *const c_char,
    name: *const c_char,
    types: *const Type,
    count: c_int,
) -> Row {
    if receiver.is_null() || name.is_null() {
        return ptr::null();
    }
    // SAFETY: Non-null keys are complete C strings supplied by the caller.
    unsafe { select(registry, receiver, name, types, count) }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_registry_rust_symbol_overload(
    registry: *const TypeRegistry,
    package: *const c_char,
    name: *const c_char,
    types: *const Type,
    count: c_int,
) -> Row {
    if registry.is_null() || package.is_null() || name.is_null() {
        return ptr::null();
    }
    // SAFETY: The caller lends complete C strings and the optional arguments.
    unsafe {
        let mut buf = [0; 512];
        let Some(qn) =
            symbol_qn(CStr::from_ptr(package), CStr::from_ptr(name), &mut buf)
        else {
            return ptr::null();
        };
        select(registry, ptr::null(), qn.as_ptr(), types, count)
    }
}
