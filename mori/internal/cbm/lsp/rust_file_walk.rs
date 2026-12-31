//! Visit Rust files, impls, and functions in resolver order.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;

use crate::ffi_output;
use crate::go_eval::native::{cbm_type_named, cbm_type_unknown};
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_sprintf};
use crate::node_helpers::cbm_node_text;
use crate::php_scopes::{cbm_scope_bind, cbm_scope_push};
use crate::rust_body_walk::{cbm_rust_resolve_body, ffi_node};
use crate::rust_bounds::cbm_rust_collect_bounds;
use crate::rust_call_output::cbm_rust_emit_resolved;
use crate::rust_macro_rules::cbm_rust_collect_macro_rules;
use crate::rust_path::cbm_rust_path_strip_impl_args;
use crate::rust_rustdoc::cbm_type_reference;
use crate::rust_statement::{
    cbm_rust_bind_pattern, cbm_rust_process_statement,
    cbm_rust_statement_parse_type, cbm_rust_statement_resolve_path,
};

type Name = *const c_char;
type Scope = *mut c_void;

#[repr(C)]
struct FileView {
    arena: *mut Arena,
    source: Name,
    module: Name,
    scope: *mut Scope,
    caller: *mut Name,
    self_type: *mut Name,
    self_trait: *mut Name,
    bound_count: *mut c_int,
    use_scope: *mut *const c_void,
}

unsafe extern "C" {
    fn cbm_rust_file_view(ctx: *mut c_void) -> FileView;
    fn cbm_rust_file_declared_module(ctx: *mut c_void, name: Name);
}

struct File {
    ctx: *mut c_void,
    view: FileView,
}

impl File {
    /// # Safety
    /// The node and source must remain live through the copy.
    unsafe fn text(&self, node: Node<'_>) -> *mut c_char {
        // SAFETY: The node borrows the tree for this source.
        unsafe {
            cbm_node_text(
                self.view.arena.cast(),
                *node.as_raw(),
                self.view.source,
            )
        }
    }

    /// # Safety
    /// All names must be borrowed and terminated for the duration of the format.
    unsafe fn qualify(&self, parent: Name, name: Name) -> Name {
        // SAFETY: The C constructor copies the borrowed name components.
        unsafe {
            cbm_arena_sprintf(
                self.view.arena,
                ffi_output::c_str(c"%s.%s"),
                parent,
                name,
            )
        }
    }

    /// # Safety
    /// The function and context must borrow this same file.
    unsafe fn function(&self, node: Node<'_>, parent: Name) {
        // SAFETY: Every scope or type change targets a field of the current context.
        unsafe {
            let Some(name) = node.field(c"name") else {
                return;
            };
            let name = self.text(name);
            if name.is_null() || *name == 0 {
                return;
            }
            let parent = if parent.is_null() {
                self.view.module
            } else {
                parent
            };
            ffi_output::write(self.view.caller, self.qualify(parent, name));
            let saved_scope = *self.view.scope;
            let saved_bounds = *self.view.bound_count;
            ffi_output::write(
                self.view.scope,
                cbm_scope_push(self.view.arena, saved_scope),
            );
            cbm_rust_collect_bounds(self.ctx, self.view.source, ffi_node(&node));
            if let Some(parameters) = node.field(c"parameters") {
                for param in parameters.named_children() {
                    match param.kind().to_bytes() {
                        b"self_parameter"
                            if !(*self.view.self_type).is_null() =>
                        {
                            let text = self.text(param);
                            let named = cbm_type_named(
                                self.view.arena.cast(),
                                *self.view.self_type,
                            );
                            let ty = if !text.is_null()
                                && CStr::from_ptr(text)
                                    .to_bytes()
                                    .contains(&b'&')
                            {
                                cbm_type_reference(self.view.arena.cast(), named)
                            } else {
                                named
                            };
                            cbm_scope_bind(
                                *self.view.scope,
                                ffi_output::c_str(c"self"),
                                ty,
                            );
                        }
                        b"parameter" => {
                            let ty = param.field(c"type").map_or_else(
                                || cbm_type_unknown(),
                                |ty| {
                                    cbm_rust_statement_parse_type(
                                        self.ctx,
                                        ffi_node(&ty),
                                    )
                                },
                            );
                            if let Some(pattern) = param.field(c"pattern") {
                                cbm_rust_bind_pattern(
                                    self.ctx,
                                    ffi_node(&pattern),
                                    ty,
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
            if let Some(body) = node.field(c"body") {
                cbm_rust_resolve_body(self.ctx, ffi_node(&body));
            }
            ffi_output::write(self.view.scope, saved_scope);
            ffi_output::write(self.view.caller, null());
            ffi_output::write(self.view.bound_count, saved_bounds);
        }
    }

    /// # Safety
    /// The type parameter node and name must remain live.
    unsafe fn is_type_param(&self, declaration: Node<'_>, name: &CStr) -> bool {
        // SAFETY: The AST and its copied parameter text borrow the current file.
        unsafe {
            declaration.field(c"type_parameters").is_some_and(|list| {
                list.named_children().any(|param| {
                    let kind = param.kind().to_bytes();
                    if !matches!(
                        kind,
                        b"type_identifier" | b"constrained_type_parameter"
                    ) {
                        return false;
                    }
                    let mut text = self.text(param);
                    if text.is_null() {
                        return false;
                    }
                    if kind == b"constrained_type_parameter"
                        && let Some(left) = param.field(c"left")
                    {
                        text = self.text(left);
                    }
                    !text.is_null() && CStr::from_ptr(text) == name
                })
            })
        }
    }

    /// # Safety
    /// The impl and its function nodes must belong to the current file.
    unsafe fn implementation(&self, node: Node<'_>) {
        // SAFETY: Clause names, the receiver and context remain live during the walk.
        unsafe {
            let Some(subject) = node.field(c"type") else {
                return;
            };
            let text = self.text(subject);
            if text.is_null() {
                return;
            }
            cbm_rust_path_strip_impl_args(text);
            let trait_node = node.field(c"trait");
            let blanket = trait_node.is_some()
                && self.is_type_param(node, CStr::from_ptr(text));
            let effective = if blanket {
                trait_node.map_or(null(), |ty| self.text(ty).cast_const())
            } else {
                text
            };
            let receiver = cbm_rust_statement_resolve_path(self.ctx, effective);
            if receiver.is_null() {
                return;
            }
            // The graph files these methods under this module, even when the
            // type is imported.
            let owner = match subject.kind().to_bytes() {
                b"type_identifier" | b"generic_type" if !blanket => {
                    self.qualify(self.view.module, text)
                }
                _ => receiver,
            };
            let saved_self = *self.view.self_type;
            let saved_trait = *self.view.self_trait;
            ffi_output::write(self.view.self_type, receiver);
            ffi_output::write(self.view.self_trait, null());
            let trait_name =
                trait_node.filter(|_| !blanket).map_or(null(), |ty| {
                    cbm_rust_statement_resolve_path(self.ctx, self.text(ty))
                });
            ffi_output::write(self.view.self_trait, trait_name);
            if let Some(body) = node.field(c"body") {
                for method in body
                    .named_children()
                    .filter(|method| method.kind() == c"function_item")
                {
                    self.function(method, owner);
                }
            }
            ffi_output::write(self.view.self_type, saved_self);
            ffi_output::write(self.view.self_trait, saved_trait);
        }
    }

    /// # Safety
    /// The source file, context, and output buffers stay live for all passes.
    unsafe fn process(&self, root: Node<'_>) {
        // SAFETY: Each pass uses descendants of this same file.
        unsafe {
            cbm_rust_collect_macro_rules(self.ctx, ffi_node(&root));
            for declaration in root.children().filter(|item| {
                item.kind() == c"mod_item" && item.field(c"body").is_none()
            }) {
                let Some(name) = declaration.field(c"name") else {
                    continue;
                };
                let name = self.text(name);
                if name.is_null() {
                    continue;
                }
                cbm_rust_file_declared_module(self.ctx, name);
                let saved = *self.view.caller;
                ffi_output::write(self.view.caller, self.view.module);
                cbm_rust_emit_resolved(
                    self.ctx,
                    self.qualify(self.view.module, name),
                    ffi_output::c_str(c"lsp_mod_decl"),
                    0.70,
                    null(),
                );
                ffi_output::write(self.view.caller, saved);
            }
            for declaration in root.children().filter(|item| {
                matches!(item.kind().to_bytes(), b"const_item" | b"static_item")
            }) {
                cbm_rust_process_statement(self.ctx, ffi_node(&declaration));
            }
            for item in root.children() {
                self.item(item);
                if item.kind() == c"mod_item"
                    && let Some(body) = item.field(c"body")
                {
                    ffi_output::write(
                        self.view.use_scope,
                        item.as_raw().identity(),
                    );
                    for item in body.children() {
                        self.item(item);
                    }
                    ffi_output::write(self.view.use_scope, null());
                }
            }
        }
    }

    /// # Safety
    /// The AST item belongs to the active source file.
    unsafe fn item(&self, item: Node<'_>) {
        // SAFETY: Each item uses the current file's borrowed scope data.
        unsafe {
            match item.kind().to_bytes() {
                b"function_item" => self.function(item, null()),
                b"impl_item" => self.implementation(item),
                _ => {}
            }
        }
    }
}

/// # Safety
/// The native context and root must borrow the same live source.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_process_file(
    ctx: *mut c_void,
    root: &RawNode,
) {
    if ctx.is_null() || root.is_null() {
        return;
    }
    // SAFETY: The caller supplies a live context and its matching native tree.
    unsafe {
        File {
            ctx,
            view: cbm_rust_file_view(ctx),
        }
        .process(Node::from_root(root))
    };
}
