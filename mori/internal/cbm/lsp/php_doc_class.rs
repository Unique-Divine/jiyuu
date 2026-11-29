//! Read class-level PHPDoc aliases, templates, parents, properties, and methods.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use crate::go_eval::native::{Type, TypeView, view_type};
use crate::native_type_registry::{
    Arena, RegisteredType, TypeRegistry, cbm_arena_alloc,
};
use crate::php_expr::cbm_php_template_view;
use crate::php_names::cbm_php_scope_view;
use crate::php_property_types::{Fields, cbm_php_add_field};
use crate::php_resolver::native::PhpContext;

unsafe extern "C" {
    fn cbm_arena_strndup(
        arena: *mut c_void,
        text: *const c_char,
        len: usize,
    ) -> *mut c_char;
    fn php_resolve_phpdoc_type(
        ctx: *mut PhpContext,
        text: *const c_char,
    ) -> Type;
    fn cbm_php_add_phpstan_alias(
        ctx: *mut PhpContext,
        name: *const c_char,
        ty: Type,
    );
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    pub(crate) fn cbm_php_own_type(
        reg: *mut TypeRegistry,
        class: *const c_char,
    ) -> *mut RegisteredType;
    pub(crate) fn cbm_php_ast_parents(
        row: *const RegisteredType,
    ) -> *const *const c_char;
    pub(crate) fn cbm_php_set_ast_parents(
        row: *mut RegisteredType,
        parents: *const *const c_char,
    );
    fn cbm_php_set_doc_templates(
        row: *mut RegisteredType,
        names: *const *const c_char,
    );
    fn cbm_php_add_doc_method(
        reg: *mut TypeRegistry,
        arena: *mut Arena,
        class: *const c_char,
        name: *const c_char,
        returns: Type,
    );
}

fn scan<'a>(
    mut doc: &'a [u8],
    tag: &[u8],
    mut visit: impl FnMut(&'a [u8]) -> &'a [u8],
) {
    while let Some(at) = doc.windows(tag.len()).position(|bytes| bytes == tag) {
        doc = visit(&doc[at + tag.len()..]);
    }
}

fn horizontal(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

fn word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn space_or_newline(byte: u8) -> bool {
    horizontal(byte) || byte == b'\n'
}

fn before(bytes: &[u8], end: impl FnMut(u8) -> bool) -> (&[u8], &[u8]) {
    bytes.split_at(bytes.iter().copied().position(end).unwrap_or(bytes.len()))
}

fn skip_spaces(bytes: &[u8]) -> &[u8] {
    before(bytes, |byte| !horizontal(byte)).1
}

fn identifier(bytes: &[u8]) -> (&[u8], &[u8]) {
    before(bytes, |byte| !word(byte))
}

fn alias_type(bytes: &[u8]) -> (&[u8], &[u8]) {
    let mut brackets = 0;
    let mut index = 0;
    let parts = before(bytes, |byte| {
        let stop = match byte {
            b'\n' => true,
            b'<' => {
                brackets += 1;
                false
            }
            b'>' => {
                brackets -= 1;
                false
            }
            _ => brackets == 0 && index != 0 && horizontal(byte),
        };
        index += 1;
        stop
    });
    let type_len = parts
        .0
        .iter()
        .rposition(|&byte| !horizontal(byte))
        .map_or(0, |i| i + 1);
    (&parts.0[..type_len], parts.1)
}

fn parent_type(bytes: &[u8]) -> (&[u8], &[u8]) {
    let mut brackets = 0;
    for (i, &byte) in bytes.iter().enumerate() {
        match byte {
            b'\n' => return bytes.split_at(i),
            b'<' => brackets += 1,
            b'>' => {
                brackets -= 1;
                if brackets == 0 {
                    return bytes.split_at(i + 1);
                }
            }
            _ if brackets == 0 && horizontal(byte) => return bytes.split_at(i),
            _ => {}
        }
    }
    (bytes, &[])
}

struct ClassDoc {
    ctx: *mut PhpContext,
    reg: *mut TypeRegistry,
    arena: *mut Arena,
    class: *const c_char,
    fields: *mut Fields,
}

impl ClassDoc {
    fn copy(&self, bytes: &[u8]) -> *const c_char {
        unsafe {
            cbm_arena_strndup(
                self.arena.cast(),
                bytes.as_ptr().cast(),
                bytes.len(),
            )
        }
    }

    fn resolve(&self, spelling: *const c_char) -> Type {
        unsafe { php_resolve_phpdoc_type(self.ctx, spelling) }
    }

    fn templates(&self, doc: &[u8]) {
        let mut names = [ptr::null(); 16];
        let mut count = 0;
        scan(doc, b"@template", |suffix| {
            let text = if suffix.starts_with(b"-") {
                if let Some(rest) = suffix.strip_prefix(b"-covariant") {
                    rest
                } else if let Some(rest) = suffix.strip_prefix(b"-contravariant")
                {
                    rest
                } else {
                    return before(suffix, space_or_newline).1;
                }
            } else {
                suffix
            };
            let (name, remaining) = identifier(skip_spaces(text));
            if !name.is_empty() && count < names.len() {
                names[count] = self.copy(name);
                count += 1;
            }
            remaining
        });
        if count == 0 {
            return;
        }
        let bytes = (count + 1) * size_of::<*const c_char>();
        let params = unsafe { cbm_arena_alloc(self.arena, bytes) }
            .cast::<*const c_char>();
        if params.is_null() {
            return;
        }
        unsafe {
            ptr::copy_nonoverlapping(names.as_ptr(), params, count);
            params.add(count).write(ptr::null());
            cbm_ffi_mark_written(params.cast(), bytes);
            let row = cbm_php_own_type(self.reg, self.class);
            if !row.is_null() {
                cbm_php_set_doc_templates(row, params);
            }
        }
    }

    fn aliases(&self, doc: &[u8]) {
        for tag in [b"@phpstan-type".as_slice(), b"@psalm-type", b"@phan-type"] {
            scan(doc, tag, |suffix| {
                let (name, remaining) = identifier(skip_spaces(suffix));
                if name.is_empty() {
                    return remaining;
                }
                let name = self.copy(name);
                let text =
                    before(remaining, |byte| !horizontal(byte) && byte != b'=')
                        .1;
                let (spelling, remaining) = alias_type(text);
                if !spelling.is_empty() {
                    let ty = self.resolve(self.copy(spelling));
                    if !matches!(unsafe { view_type(ty) }, TypeView::Unknown) {
                        unsafe { cbm_php_add_phpstan_alias(self.ctx, name, ty) };
                    }
                }
                remaining
            });
        }
    }

    fn append_parent(&self, parent: Type) {
        let name = match unsafe { view_type(parent) } {
            TypeView::Named(name) => name.as_ptr(),
            _ => unsafe { cbm_php_template_view(parent) }.name,
        };
        if name.is_null() {
            return;
        }
        let row = unsafe { cbm_php_own_type(self.reg, self.class) };
        if row.is_null() {
            return;
        }
        let original = unsafe { cbm_php_ast_parents(row) };
        let name_text = unsafe { CStr::from_ptr(name) };
        let mut count = 0;
        if !original.is_null() {
            loop {
                let previous = unsafe { *original.add(count) };
                if previous.is_null() {
                    break;
                }
                if unsafe { CStr::from_ptr(previous) } == name_text {
                    return;
                }
                count += 1;
            }
        }
        let bytes = (count + 2) * size_of::<*const c_char>();
        let parents = unsafe { cbm_arena_alloc(self.arena, bytes) }
            .cast::<*const c_char>();
        if parents.is_null() {
            return;
        }
        unsafe {
            if count != 0 {
                ptr::copy_nonoverlapping(original, parents, count);
            }
            parents.add(count).write(name);
            parents.add(count + 1).write(ptr::null());
            cbm_ffi_mark_written(parents.cast(), bytes);
            cbm_php_set_ast_parents(row, parents);
        }
    }

    fn parents(&self, doc: &[u8]) {
        scan(doc, b"@extends", |suffix| {
            if suffix.starts_with(b"-") {
                return before(suffix, space_or_newline).1;
            }
            let (spelling, remaining) = parent_type(skip_spaces(suffix));
            if !spelling.is_empty() {
                self.append_parent(self.resolve(self.copy(spelling)));
            }
            remaining
        });
    }

    fn properties(&self, doc: &[u8]) {
        scan(doc, b"@property", |suffix| {
            let text = if suffix.starts_with(b"-") {
                before(suffix, horizontal).1
            } else {
                suffix
            };
            let (spelling, remaining) =
                before(skip_spaces(text), space_or_newline);
            if spelling.is_empty() {
                return remaining;
            }
            let spelling = self.copy(spelling);
            let remaining = skip_spaces(remaining);
            let Some(text) = remaining.strip_prefix(b"$") else {
                return remaining;
            };
            let (name, remaining) = identifier(text);
            if !name.is_empty() {
                let name = self.copy(name);
                let ty = self.resolve(spelling);
                if !matches!(unsafe { view_type(ty) }, TypeView::Unknown) {
                    unsafe {
                        cbm_php_add_field(self.fields, self.arena, name, ty)
                    };
                }
            }
            remaining
        });
    }

    fn methods(&self, doc: &[u8]) {
        scan(doc, b"@method", |suffix| {
            let mut text = skip_spaces(suffix);
            if let Some(rest) = text.strip_prefix(b"static")
                && rest.first().copied().is_some_and(horizontal)
            {
                text = skip_spaces(rest);
            }
            let (spelling, remaining) = before(text, space_or_newline);
            if spelling.is_empty() {
                return remaining;
            }
            let spelling = self.copy(spelling);
            let (name, remaining) = identifier(skip_spaces(remaining));
            if !name.is_empty() {
                let name = self.copy(name);
                let returns = self.resolve(spelling);
                unsafe {
                    cbm_php_add_doc_method(
                        self.reg, self.arena, self.class, name, returns,
                    )
                };
            }
            remaining
        });
    }
}

/// # Safety
/// C lends the live PHP context, registry, and optional field table. Both
/// non-null strings are borrowed from the file's arena.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_apply_class_doc(
    ctx: *mut PhpContext,
    reg: *mut TypeRegistry,
    class: *const c_char,
    doc: *const c_char,
    fields: *mut Fields,
) {
    if doc.is_null() || class.is_null() {
        return;
    }
    let arena = unsafe { cbm_php_scope_view(ctx) }.arena;
    let doc = unsafe { CStr::from_ptr(doc) }.to_bytes();
    let pass = ClassDoc {
        ctx,
        reg,
        arena,
        class,
        fields,
    };
    pass.templates(doc);
    pass.aliases(doc);
    pass.parents(doc);
    pass.properties(doc);
    pass.methods(doc);
}
