//! Parse the type spellings used by the PHP LSP's docblock tags.

use std::ffi::{CStr, c_char, c_int, c_void};

use crate::go_eval::native::{
    Type, cbm_type_builtin, cbm_type_named, cbm_type_unknown,
};
use crate::php_names::{cbm_php_is_builtin_type_name, php_resolve_class_name};
use crate::php_resolver::native::PhpContext;

unsafe extern "C" {
    fn cbm_arena_strndup(
        arena: *mut c_void,
        text: *const c_char,
        len: usize,
    ) -> *mut c_char;
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn cbm_php_lookup_phpstan_alias(
        ctx: *mut PhpContext,
        name: *const c_char,
    ) -> Type;
    pub(crate) fn cbm_type_template(
        arena: *mut c_void,
        name: *const c_char,
        args: *const Type,
        count: c_int,
    ) -> Type;
}

struct Parser {
    ctx: *mut PhpContext,
    arena: *mut c_void,
}

impl Parser {
    fn parse(&self, mut text: &[u8]) -> Type {
        loop {
            while let [b' ' | b'\t' | b'?', rest @ ..] = text {
                text = rest;
            }
            let end = text
                .iter()
                .position(|b| {
                    matches!(
                        b,
                        b'|' | b' ' | b'\t' | b'<' | b'\n' | b',' | b'>' | b'{'
                    )
                })
                .unwrap_or(text.len());
            if end == 0 {
                break;
            }
            let (token, suffix) = text.split_at(end);
            // SAFETY: The file arena is live and C copies this borrowed token.
            let first = unsafe {
                cbm_arena_strndup(self.arena, token.as_ptr().cast(), token.len())
            };
            if first.is_null() {
                break;
            }
            if token == b"null" {
                let Some(nonnull) = suffix.strip_prefix(b"|") else {
                    break;
                };
                text = nonnull;
                continue;
            }
            if suffix.starts_with(b"{") {
                return unsafe {
                    cbm_type_builtin(self.arena, c"array".as_ptr())
                };
            }
            let alias = unsafe { cbm_php_lookup_phpstan_alias(self.ctx, first) };
            if !alias.is_null() {
                return alias;
            }
            let builtin = unsafe { cbm_php_is_builtin_type_name(first) };
            let name = if builtin {
                first.cast_const()
            } else {
                unsafe { php_resolve_class_name(self.ctx, first) }
            };
            if name.is_null() {
                break;
            }
            if let Some(args) = suffix.strip_prefix(b"<") {
                let args = self.template_args(args);
                // SAFETY: C copies the borrowed array of live arena types.
                return unsafe {
                    if !args.is_empty() {
                        cbm_ffi_mark_written(
                            args.as_ptr().cast(),
                            size_of_val(args.as_slice()),
                        );
                    }
                    cbm_type_template(
                        self.arena,
                        name,
                        args.as_ptr(),
                        args.len() as c_int,
                    )
                };
            }
            return if builtin {
                unsafe { cbm_type_builtin(self.arena, name) }
            } else {
                unsafe { cbm_type_named(self.arena, name) }
            };
        }
        unsafe { cbm_type_unknown() }
    }

    fn template_args(&self, mut text: &[u8]) -> Vec<Type> {
        let mut args = Vec::new();
        loop {
            while let [b' ' | b'\t' | b',', rest @ ..] = text {
                text = rest;
            }
            if text.is_empty() || text.starts_with(b">") {
                return args;
            }
            let mut depth = 0;
            let end = text
                .iter()
                .position(|b| {
                    match b {
                        b'>' | b',' if depth == 0 => return true,
                        b'<' => depth += 1,
                        b'>' => depth -= 1,
                        _ => {}
                    }
                    false
                })
                .unwrap_or(text.len());
            let mut arg = &text[..end];
            while let [rest @ .., b' ' | b'\t'] = arg {
                arg = rest;
            }
            if !arg.is_empty() {
                args.push(self.parse(arg));
            }
            text = &text[end..];
        }
    }
}

/// # Safety
///
/// C supplies a live context and its arena. A non-null text pointer borrows a
/// NUL-terminated spelling for this call.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_php_resolve_phpdoc_type(
    ctx: *mut PhpContext,
    arena: *mut c_void,
    text: *const c_char,
) -> Type {
    if text.is_null() {
        return unsafe { cbm_type_unknown() };
    }
    let text = unsafe { CStr::from_ptr(text) }.to_bytes();
    Parser { ctx, arena }.parse(text)
}
