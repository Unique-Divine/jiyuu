//! Walk PHP class trait uses and method aliases in registration order.

use std::ffi::c_char;
use std::ptr;

use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::TypeRegistry;
use crate::php_names::php_resolve_class_name;
use crate::php_resolver::native::{PhpContext, cbm_php_node_text};

unsafe extern "C" {
    fn cbm_php_flatten_trait(
        ctx: *mut PhpContext,
        reg: *mut TypeRegistry,
        class: *const c_char,
        trait_name: *const c_char,
        alias: *const c_char,
        method: *const c_char,
    );
}

fn name_node(node: Node<'_>) -> bool {
    matches!(node.kind().to_bytes(), b"name" | b"qualified_name")
}

struct TraitUse {
    ctx: *mut PhpContext,
    reg: *mut TypeRegistry,
    class: *const c_char,
}

impl TraitUse {
    fn text(&self, node: Node<'_>) -> *const c_char {
        unsafe { cbm_php_node_text(self.ctx, node.as_raw()) }
    }

    fn resolve(&self, name: *const c_char) -> *const c_char {
        unsafe { php_resolve_class_name(self.ctx, name) }
    }

    fn flatten(
        &self,
        trait_name: *const c_char,
        alias: *const c_char,
        method: *const c_char,
    ) {
        if !trait_name.is_null() {
            unsafe {
                cbm_php_flatten_trait(
                    self.ctx, self.reg, self.class, trait_name, alias, method,
                )
            };
        }
    }

    fn adaptation(&self, node: Node<'_>, first: *const c_char) {
        let mut trait_name: *const c_char = ptr::null();
        let mut method: *const c_char = ptr::null();
        let mut alias = ptr::null();
        for child in node.named_children() {
            if child.kind() == c"class_constant_access_expression" {
                for name in
                    child.named_children().filter(|&node| name_node(node))
                {
                    if trait_name.is_null() {
                        trait_name = self.text(name);
                    } else {
                        method = self.text(name);
                    }
                }
            } else if child.kind() == c"name" {
                let text = self.text(child);
                if method.is_null() {
                    method = text;
                } else {
                    alias = text;
                }
            }
        }
        if !alias.is_null() && !method.is_null() {
            let trait_name = if trait_name.is_null() {
                first
            } else {
                self.resolve(trait_name)
            };
            self.flatten(trait_name, alias, method);
        }
    }

    fn visit(&self, node: Node<'_>) {
        let mut names = [ptr::null(); 16];
        let traits = node
            .named_children()
            .filter(|&child| name_node(child))
            .map(|child| self.resolve(self.text(child)))
            .filter(|name| !name.is_null());
        // Resolve all trait names before flattening mutates the registry.
        for (slot, name) in names.iter_mut().zip(traits) {
            *slot = name;
        }
        for name in names.into_iter().take_while(|name| !name.is_null()) {
            self.flatten(name, ptr::null(), ptr::null());
        }
        for block in node.named_children().filter(|child| {
            !matches!(child.kind().to_bytes(), b"use_list" | b"use_clause")
        }) {
            for clause in block
                .named_children()
                .filter(|child| child.kind() == c"use_as_clause")
            {
                self.adaptation(clause, names[0]);
            }
        }
    }
}

/// # Safety
/// C lends the live PHP context and registry, the class name, and its parsed use node.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_process_trait_use(
    ctx: *mut PhpContext,
    reg: *mut TypeRegistry,
    class: *const c_char,
    node: &RawNode,
) {
    if !node.is_null() {
        let node = unsafe { Node::from_root(node) };
        TraitUse { ctx, reg, class }.visit(node);
    }
}
