//! Refine registered PHP method returns using source hints and PHPDoc.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::go_eval::native::{Type, TypeView, cbm_type_named, view_type};
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{
    RegisteredType, TypeRegistry, cbm_arena_alloc,
};
use crate::php_doc_class::cbm_php_own_type;
use crate::php_doc_comments::cbm_php_fetch_leading_doc;
use crate::php_names::{ScopeView, cbm_php_scope_view};
use crate::php_resolver::native::PhpContext;
use crate::php_trait_flatten::{
    cbm_php_method_view, cbm_php_registry_func_count, cbm_php_registry_func_row,
    cbm_type_func_replace_returns,
};
use crate::php_type_node::cbm_php_parse_type_node;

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
    fn cbm_php_set_class_scope(
        ctx: *mut PhpContext,
        class: *const c_char,
        parent: *const c_char,
    );
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn cbm_php_own_template_names(
        row: *const RegisteredType,
    ) -> *const *const c_char;
    fn cbm_php_method_start(
        reg: *const TypeRegistry,
        class: *const c_char,
        name: *const c_char,
    ) -> c_int;
    fn cbm_php_set_method_signature(
        reg: *mut TypeRegistry,
        index: c_int,
        signature: Type,
    );
}

fn documented_return(doc: &[u8]) -> Option<&[u8]> {
    let tag = b"@return";
    let at = doc.windows(tag.len()).position(|bytes| bytes == tag)?;
    let mut rest = &doc[at + tag.len()..];
    while let [b' ' | b'\t', next @ ..] = rest {
        rest = next;
    }
    let mut depth = 0;
    let count = rest
        .iter()
        .position(|&byte| match byte {
            b'\n' => true,
            b'<' => {
                depth += 1;
                false
            }
            b'>' => {
                depth -= 1;
                false
            }
            b' ' | b'\t' => depth == 0,
            _ => false,
        })
        .unwrap_or(rest.len());
    (count != 0).then_some(&rest[..count])
}

struct MethodReturn {
    ctx: *mut PhpContext,
    reg: *mut TypeRegistry,
    class: *const c_char,
    name: *const c_char,
    view: ScopeView,
}

impl MethodReturn {
    fn patch(&self, ty: Type) {
        if matches!(unsafe { view_type(ty) }, TypeView::Unknown) {
            return;
        }
        let first =
            unsafe { cbm_php_method_start(self.reg, self.class, self.name) };
        let end = unsafe { cbm_php_registry_func_count(self.reg) };
        let class = unsafe { CStr::from_ptr(self.class) };
        let name = unsafe { CStr::from_ptr(self.name) };
        for i in first..end {
            let row = unsafe { cbm_php_registry_func_row(self.reg, i) };
            let method = unsafe { cbm_php_method_view(row) };
            if method.receiver.is_null()
                || method.name.is_null()
                || unsafe { CStr::from_ptr(method.receiver) } != class
                || unsafe { CStr::from_ptr(method.name) } != name
            {
                continue;
            }
            let bytes = 2 * size_of::<Type>();
            let returns = unsafe { cbm_arena_alloc(self.view.arena, bytes) }
                .cast::<Type>();
            if !returns.is_null() {
                unsafe {
                    returns.write(ty);
                    returns.add(1).write(ptr::null());
                    cbm_ffi_mark_written(returns.cast(), bytes);
                    let signature = cbm_type_func_replace_returns(
                        self.view.arena.cast(),
                        method.signature,
                        returns,
                    );
                    cbm_php_set_method_signature(self.reg, i, signature);
                }
            }
            break;
        }
    }

    fn has_template(&self, wanted: &[u8]) -> bool {
        let row = unsafe { cbm_php_own_type(self.reg, self.class) };
        if row.is_null() {
            return false;
        }
        let mut names = unsafe { cbm_php_own_template_names(row) };
        if names.is_null() {
            return false;
        }
        loop {
            let name = unsafe { *names };
            if name.is_null() {
                return false;
            }
            if unsafe { CStr::from_ptr(name) }.to_bytes() == wanted {
                return true;
            }
            names = unsafe { names.add(1) };
        }
    }

    fn declared(&self, node: Node<'_>) {
        let Some(hint) = node.field(c"return_type") else {
            return;
        };
        if self.name.is_null() {
            return;
        }
        let ty = unsafe {
            cbm_php_set_class_scope(
                self.ctx,
                self.class,
                self.view.parent_class,
            );
            let ty = cbm_php_parse_type_node(
                self.ctx,
                self.view.arena.cast(),
                hint.as_raw(),
            );
            cbm_php_set_class_scope(
                self.ctx,
                self.view.enclosing_class,
                self.view.parent_class,
            );
            ty
        };
        self.patch(ty);
    }

    fn documented(&self, node: Node<'_>) {
        let raw = unsafe {
            cbm_php_fetch_leading_doc(self.ctx, self.view.arena, node.as_raw())
        };
        if raw.is_null() || self.name.is_null() {
            return;
        }
        let doc = unsafe { CStr::from_ptr(raw) }.to_bytes();
        let Some(spelling) = documented_return(doc) else {
            return;
        };
        let name = unsafe {
            cbm_arena_strndup(
                self.view.arena.cast(),
                spelling.as_ptr().cast(),
                spelling.len(),
            )
        };
        if name.is_null() {
            return;
        }
        let ty = unsafe {
            if matches!(spelling, b"$this" | b"static" | b"self") {
                cbm_type_named(self.view.arena.cast(), self.class)
            } else if self.has_template(spelling) {
                cbm_type_named(self.view.arena.cast(), name)
            } else {
                php_resolve_phpdoc_type(self.ctx, name)
            }
        };
        self.patch(ty);
    }
}

/// # Safety
/// The context, registry, class, method name, and parsed AST stay live.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_refine_method_return(
    ctx: *mut PhpContext,
    reg: *mut TypeRegistry,
    class: *const c_char,
    method: *const c_char,
    node: &RawNode,
) {
    if node.is_null() {
        return;
    }
    let node = unsafe { Node::from_root(node) };
    let view = unsafe { cbm_php_scope_view(ctx) };
    let pass = MethodReturn {
        ctx,
        reg,
        class,
        name: method,
        view,
    };
    pass.declared(node);
    pass.documented(node);
}
