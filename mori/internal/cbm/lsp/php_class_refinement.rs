//! Refine PHP class, trait, interface, and enum rows from their parsed declarations.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use crate::go_eval::native::cbm_type_named;
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{Arena, TypeRegistry, cbm_arena_alloc};
use crate::php_doc_class::{
    cbm_php_apply_class_doc, cbm_php_ast_parents, cbm_php_own_type,
    cbm_php_set_ast_parents,
};
use crate::php_doc_comments::cbm_php_fetch_leading_doc;
use crate::php_method_returns::cbm_php_refine_method_return;
use crate::php_names::{
    ScopeView, cbm_arena_sprintf, cbm_php_scope_view, php_resolve_class_name,
};
use crate::php_property_types::{
    Fields, cbm_php_add_field, cbm_php_collect_property_types,
};
use crate::php_resolver::native::{PhpContext, cbm_php_node_text};
use crate::php_trait_uses::cbm_php_process_trait_use;

#[repr(C)]
struct FieldTable {
    _opaque: [u8; 0],
}

unsafe extern "C" {
    fn cbm_arena_strdup(arena: *mut Arena, text: *const c_char) -> *mut c_char;
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn cbm_php_begin_trait_index(ctx: *mut PhpContext) -> *mut c_void;
    fn cbm_php_finish_trait_index(ctx: *mut PhpContext, previous: *mut c_void);
    fn cbm_php_fields_for(
        table: *mut FieldTable,
        class: *const c_char,
        arena: *mut Arena,
    ) -> *mut Fields;
}

struct Refine {
    ctx: *mut PhpContext,
    reg: *mut TypeRegistry,
    fields: *mut FieldTable,
    view: ScopeView,
}

impl Refine {
    fn text(&self, node: Node<'_>) -> *const c_char {
        unsafe { cbm_php_node_text(self.ctx, node.as_raw()) }
    }

    fn class_name(&self, node: Node<'_>) -> Option<*const c_char> {
        let name = self.text(node.field(c"name")?);
        if name.is_null() {
            return None;
        }
        let class = unsafe {
            if self.view.module.is_null() {
                cbm_arena_strdup(self.view.arena, name)
            } else {
                cbm_arena_sprintf(
                    self.view.arena,
                    c"%s.%s".as_ptr(),
                    self.view.module,
                    name,
                )
            }
        };
        (!class.is_null()).then_some(class)
    }

    fn merge_parents(&self, class: *const c_char, node: Node<'_>) {
        let clauses = node.named_children().filter(|child| {
            matches!(
                child.kind().to_bytes(),
                b"base_clause" | b"class_interface_clause"
            )
        });
        let parents = clauses
            .flat_map(|clause| {
                clause.named_children().filter(|child| {
                    matches!(
                        child.kind().to_bytes(),
                        b"name" | b"qualified_name"
                    )
                })
            })
            .map(|name| unsafe {
                php_resolve_class_name(self.ctx, self.text(name))
            })
            .filter(|name| !name.is_null());
        let mut pending = [ptr::null(); 16];
        let mut end = 0;
        for (slot, name) in pending.iter_mut().zip(parents) {
            *slot = name;
            end += 1;
        }
        if end == 0 {
            return;
        }
        let row = unsafe { cbm_php_own_type(self.reg, class) };
        if row.is_null() {
            return;
        }
        let old = unsafe { cbm_php_ast_parents(row) };
        let mut len = 0;
        if !old.is_null() {
            while !unsafe { *old.add(len) }.is_null() {
                len += 1;
            }
        }
        let old = if len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(old, len) }
        };
        // The earlier list determines which names are already present. Two
        // identical nodes in the new list keep their original order.
        let mut new_count = 0;
        for i in 0..end {
            let name = unsafe { CStr::from_ptr(pending[i]) };
            if !old
                .iter()
                .any(|&parent| unsafe { CStr::from_ptr(parent) } == name)
            {
                pending[new_count] = pending[i];
                new_count += 1;
            }
        }
        if new_count == 0 {
            return;
        }
        let bytes = (len + new_count + 1) * size_of::<*const c_char>();
        let expanded = unsafe { cbm_arena_alloc(self.view.arena, bytes) }
            .cast::<*const c_char>();
        if expanded.is_null() {
            return;
        }
        unsafe {
            ptr::copy_nonoverlapping(old.as_ptr(), expanded, len);
            ptr::copy_nonoverlapping(
                pending.as_ptr(),
                expanded.add(len),
                new_count,
            );
            expanded.add(len + new_count).write(ptr::null());
            cbm_ffi_mark_written(expanded.cast(), bytes);
            cbm_php_set_ast_parents(row, expanded);
        }
    }

    fn method(&self, class: *const c_char, fields: *mut Fields, node: Node<'_>) {
        let name = node
            .field(c"name")
            .map_or(ptr::null(), |name| self.text(name));
        let is_constructor =
            !name.is_null() && unsafe { CStr::from_ptr(name) } == c"__construct";
        if let Some(parameters) = node.field(c"parameters") {
            for param in parameters
                .named_children()
                .filter(|param| param.kind() == c"property_promotion_parameter")
            {
                unsafe {
                    cbm_php_collect_property_types(
                        self.ctx,
                        param.as_raw(),
                        fields,
                    )
                };
            }
        }
        if is_constructor {
            unsafe {
                cbm_php_collect_property_types(self.ctx, node.as_raw(), fields)
            };
        }
        unsafe {
            cbm_php_refine_method_return(
                self.ctx,
                self.reg,
                class,
                name,
                node.as_raw(),
            )
        };
    }

    fn class(&self, node: Node<'_>) {
        let Some(class) = self.class_name(node) else {
            return;
        };
        let fields =
            unsafe { cbm_php_fields_for(self.fields, class, self.view.arena) };
        if fields.is_null() {
            return;
        }
        let doc = unsafe {
            cbm_php_fetch_leading_doc(self.ctx, self.view.arena, node.as_raw())
        };
        if !doc.is_null() {
            unsafe {
                cbm_php_apply_class_doc(self.ctx, self.reg, class, doc, fields)
            };
        }
        self.merge_parents(class, node);
        let body = node
            .field(c"body")
            .or_else(|| {
                node.children()
                    .find(|child| child.kind() == c"declaration_list")
            })
            .or_else(|| {
                node.children()
                    .find(|child| child.kind() == c"enum_declaration_list")
            });
        let Some(body) = body else {
            return;
        };
        for member in body.named_children() {
            match member.kind().to_bytes() {
                b"property_declaration" => unsafe {
                    cbm_php_collect_property_types(
                        self.ctx,
                        member.as_raw(),
                        fields,
                    )
                },
                b"enum_case" => {
                    if let Some(name) = member
                        .named_children()
                        .find(|child| child.kind() == c"name")
                    {
                        let name = self.text(name);
                        if !name.is_null() {
                            unsafe {
                                let ty = cbm_type_named(
                                    self.view.arena.cast(),
                                    class,
                                );
                                cbm_php_add_field(
                                    fields,
                                    self.view.arena,
                                    name,
                                    ty,
                                );
                            }
                        }
                    }
                }
                b"use_declaration" => unsafe {
                    cbm_php_process_trait_use(
                        self.ctx,
                        self.reg,
                        class,
                        member.as_raw(),
                    )
                },
                b"method_declaration" => self.method(class, fields, member),
                _ => {}
            }
        }
    }

    fn visit(&self, root: Node<'_>, traits_first: bool) {
        let mut pending = [None; 256];
        pending[0] = Some(root);
        let mut next = 1;
        while next != 0 {
            next -= 1;
            let Some(node) = pending[next].take() else {
                continue;
            };
            let selected = if traits_first {
                matches!(
                    node.kind().to_bytes(),
                    b"trait_declaration" | b"interface_declaration"
                )
            } else {
                matches!(
                    node.kind().to_bytes(),
                    b"class_declaration" | b"enum_declaration"
                )
            };
            if selected {
                self.class(node);
            }
            for child in node.named_children().take(pending.len() - next) {
                pending[next] = Some(child);
                next += 1;
            }
        }
    }
}

/// # Safety
/// The live file context, registry, field table, and parsed source are borrowed.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_php_collect_class_fields_rust(
    ctx: *mut PhpContext,
    reg: *mut TypeRegistry,
    root: &RawNode,
    fields: *mut FieldTable,
) {
    if root.is_null() {
        return;
    }
    let root = unsafe { Node::from_root(root) };
    let view = unsafe { cbm_php_scope_view(ctx) };
    let pass = Refine {
        ctx,
        reg,
        fields,
        view,
    };
    let previous = unsafe { cbm_php_begin_trait_index(ctx) };
    // Copy trait methods only after their declared and documented returns are set.
    pass.visit(root, true);
    pass.visit(root, false);
    unsafe { cbm_php_finish_trait_index(ctx, previous) };
}
