//! PHP LSP name normalization and class-relative name resolution.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use crate::native_type_registry::{Arena, TypeRegistry, cbm_arena_alloc};
use crate::php_resolver::native::PhpContext;
use crate::php_use_table::{CLASS, cbm_php_find_use};

#[repr(C)]
pub(crate) struct ScopeView {
    pub(crate) arena: *mut Arena,
    pub(crate) scope: *mut c_void,
    pub(crate) enclosing_function: *const c_char,
    pub(crate) enclosing_class: *const c_char,
    pub(crate) parent_class: *const c_char,
    pub(crate) module: *const c_char,
    pub(crate) registry: *const TypeRegistry,
    pub(crate) namespace: *const c_char,
}

// The Java type-node module declares cbm_arena_sprintf with an untyped arena
// pointer and a `*const c_char` result. Both name the same variadic C function
// and pass pointers, so the ABI is identical. Rust reports the clash on
// whichever declaration it sees second, so both blocks carry the allowance.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    pub(crate) fn cbm_php_scope_view(ctx: *const PhpContext) -> ScopeView;
    fn cbm_arena_strndup(
        arena: *mut c_void,
        text: *const c_char,
        len: usize,
    ) -> *mut c_char;
    pub(crate) fn cbm_arena_sprintf(
        arena: *mut Arena,
        format: *const c_char,
        ...
    ) -> *mut c_char;
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
}

pub(crate) fn is_builtin(name: &[u8]) -> bool {
    matches!(
        name,
        b"int"
            | b"integer"
            | b"float"
            | b"double"
            | b"string"
            | b"bool"
            | b"boolean"
            | b"array"
            | b"callable"
            | b"iterable"
            | b"object"
            | b"void"
            | b"mixed"
            | b"never"
            | b"null"
            | b"true"
            | b"false"
            | b"self"
            | b"static"
            | b"parent"
    )
}

/// # Safety
/// A non-null candidate is a borrowed NUL-terminated name.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_is_builtin_type_name(
    name: *const c_char,
) -> bool {
    !name.is_null() && is_builtin(unsafe { CStr::from_ptr(name) }.to_bytes())
}

/// # Safety
/// The caller lends the live arena that owns the resulting string.
pub(crate) unsafe fn dotted(arena: *mut Arena, name: &[u8]) -> *mut c_char {
    let out = unsafe { cbm_arena_alloc(arena, name.len() + 1) }.cast::<u8>();
    if out.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: The arena returned name.len() + 1 writable bytes.
    unsafe {
        for (i, &byte) in name.iter().enumerate() {
            out.add(i).write(if byte == b'\\' { b'.' } else { byte });
        }
        out.add(name.len()).write(0);
        cbm_ffi_mark_written(out.cast(), name.len() + 1);
        out.add(usize::from(*out == b'.')).cast()
    }
}

/// # Safety
/// C lends a file arena and a nullable NUL-terminated namespace name.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_php_ns_to_dot(
    arena: *mut Arena,
    name: *const c_char,
) -> *mut c_char {
    if name.is_null() {
        return ptr::null_mut();
    }
    unsafe { dotted(arena, CStr::from_ptr(name).to_bytes()) }
}

/// # Safety
/// A non-null name is a NUL-terminated string and outlives the returned suffix.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_short_name(
    name: *const c_char,
) -> *const c_char {
    if name.is_null() {
        return ptr::null();
    }
    let name = unsafe { CStr::from_ptr(name) };
    let offset = name
        .to_bytes()
        .iter()
        .rposition(|byte| matches!(byte, b'.' | b'\\'))
        .map_or(0, |i| i + 1);
    unsafe { name.as_ptr().add(offset) }
}

/// # Safety
/// C lends a live context and a nullable NUL-terminated name. The result
/// borrows the context or is allocated in its file arena.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn php_resolve_class_name(
    ctx: *mut PhpContext,
    name: *const c_char,
) -> *const c_char {
    if name.is_null() {
        return ptr::null();
    }
    let name = unsafe { CStr::from_ptr(name) }.to_bytes();
    if name.is_empty() {
        return ptr::null();
    }
    let view = unsafe { cbm_php_scope_view(ctx) };
    match name {
        b"self" | b"static" => return view.enclosing_class,
        b"parent" => return view.parent_class,
        _ if is_builtin(name) => return ptr::null(),
        [b'\\', absolute @ ..] => {
            return unsafe { dotted(view.arena, absolute) };
        }
        _ => {}
    }

    let separator = name.iter().position(|&byte| byte == b'\\');
    let split = separator.unwrap_or(name.len());
    let first = unsafe {
        cbm_arena_strndup(view.arena.cast(), name.as_ptr().cast(), split)
    };
    let target = unsafe { cbm_php_find_use(ctx, first, CLASS) };
    if !target.is_null() {
        if separator.is_some() {
            let rest = unsafe { dotted(view.arena, &name[split..]) };
            return unsafe {
                cbm_arena_sprintf(view.arena, c"%s%s".as_ptr(), target, rest)
            };
        }
        return target;
    }
    let relative = unsafe { dotted(view.arena, name) };
    if !view.module.is_null() && unsafe { *view.module } != 0 {
        return unsafe {
            cbm_arena_sprintf(
                view.arena,
                c"%s.%s".as_ptr(),
                view.module,
                relative,
            )
        };
    }
    relative
}
