//! C-family file and namespace walks and declaration registration.

use std::ffi::{c_char, c_int, c_void};
use std::slice;

use crate::c_value_expr::{Context as Ast, named};
use crate::ffi_output::{c_str, write, written};
use crate::go_eval::native::Type;
use crate::java_access::cbm_type_is_unknown;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{cbm_arena_sprintf, cbm_registry_lookup_func};
use crate::rust_rustdoc::cbm_type_reference;

type Name = *const c_char;
type Node<'a> = BorrowedNode<'a>;
type Walk = unsafe extern "C" fn(*mut c_void, *const RawNode);

const FILE_BIND_DEPTH: usize = 512;

#[repr(C)]
struct FileWalk {
    native: *mut c_void,
    resolved_count: *mut c_int,
    failed: unsafe extern "C" fn(*const c_void) -> bool,
    walk: Walk,
    release: unsafe extern "C" fn(*mut c_void),
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_process_file(file: &FileWalk, root: RawNode) {
    if root.is_null() {
        return;
    }
    // SAFETY: C keeps the tree, context and optional output count alive
    // across the callbacks. No borrow of the count survives the walk.
    unsafe {
        let before = file.resolved_count.as_ref().copied();
        written(&root, 1);
        (file.walk)(file.native, &root);
        (file.release)(file.native);
        // The caller may have already emitted rows from another source pass.
        if (file.failed)(file.native)
            && let Some(before) = before
        {
            write(file.resolved_count, before);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_test_owners_complete(
    owner_error: bool,
    seen: c_int,
    owners: *const c_void,
    count: c_int,
    has_role: unsafe extern "C" fn(*const c_void, c_int) -> bool,
) -> bool {
    if owner_error {
        return false;
    }
    if owners.is_null() {
        return true;
    }
    // SAFETY: C lends at least count definition rows in the configured result.
    let expected = (0..count)
        .filter(|&index| unsafe { has_role(owners, index) })
        .count();
    usize::try_from(seen) == Ok(expected)
}

#[repr(C)]
struct Context {
    ast: Ast,
    namespace: *mut Name,
    in_template: *mut bool,
    type_params: *mut *const Name,
    defaults: *mut *const Type,
    param_count: *mut c_int,
    shared_registry: bool,
    failed: unsafe extern "C" fn(*const c_void) -> bool,
    configured: unsafe extern "C" fn(*mut c_void, *const RawNode) -> bool,
    function: Walk,
    class: Walk,
    bind: Walk,
    call: Walk,
    parse_template: Walk,
    build_qn: unsafe extern "C" fn(*mut c_void, Name) -> Name,
    register: unsafe extern "C" fn(*mut c_void, Name, Name, Type),
}

fn container(node: &[u8]) -> bool {
    matches!(
        node,
        b"preproc_if"
            | b"preproc_ifdef"
            | b"preproc_else"
            | b"preproc_elif"
            | b"preproc_elifdef"
            | b"linkage_specification"
            | b"declaration_list"
    )
}

impl Context {
    unsafe fn visit(&self, walk: Walk, node: Node<'_>) {
        // SAFETY: C borrows the live node and resolver synchronously.
        unsafe {
            written(node.as_raw(), 1);
            walk(self.ast.native, node.as_raw());
        }
    }

    unsafe fn bind_file_item(&self, item: Node<'_>, depth: usize) {
        // SAFETY: C lends the live source tree and its resolver context.
        unsafe {
            match item.kind().to_bytes() {
                b"using_declaration"
                | b"alias_declaration"
                | b"type_definition"
                | b"namespace_alias_definition"
                | b"declaration" => self.visit(self.bind, item),
                b"template_declaration" => {
                    for declaration in named(item) {
                        if matches!(
                            declaration.kind().to_bytes(),
                            b"alias_declaration" | b"type_definition"
                        ) {
                            self.visit(self.bind, declaration);
                        }
                    }
                }
                kind if depth < FILE_BIND_DEPTH && container(kind) => {
                    for child in item.children().filter(|child| child.is_named())
                    {
                        self.bind_file_item(child, depth + 1);
                    }
                }
                _ => {}
            }
        }
    }

    unsafe fn namespace(&self, node: Node<'_>) {
        // SAFETY: C lends writable namespace state and owns the copied strings.
        unsafe {
            let previous = self.namespace.read();
            if let Some(name) = node.field(c"name") {
                let name = self.ast.text(name);
                if !name.is_null() {
                    let prefix = if previous.is_null() {
                        self.ast.module
                    } else {
                        previous
                    };
                    let namespace = if prefix.is_null() {
                        name
                    } else {
                        cbm_arena_sprintf(
                            self.ast.arena,
                            c_str(c"%s.%s"),
                            prefix,
                            name,
                        )
                    };
                    write(self.namespace, namespace);
                }
            }
            if let Some(body) = node.field(c"body") {
                for child in body.children() {
                    self.body_child(child);
                }
            }
            write(self.namespace, previous);
        }
    }

    unsafe fn register_declaration(
        &self,
        declaration: Node<'_>,
        declarator: Node<'_>,
    ) {
        // SAFETY: The declaration borrows the tree and C lends the registry and arena.
        unsafe {
            let kind = declarator.kind().to_bytes();
            let inner = match kind {
                b"reference_declarator" => declarator.named_child(0),
                b"pointer_declarator" => declarator
                    .named_child_count()
                    .checked_sub(1)
                    .and_then(|last| declarator.named_child(last)),
                _ => Some(declarator),
            };
            let Some(function) =
                inner.filter(|node| node.kind() == c"function_declarator")
            else {
                return;
            };
            let Some(name) = function.field(c"declarator") else {
                return;
            };
            let name = self.ast.text(name);
            if name.is_null() || *name == 0 {
                return;
            }
            let Some(mut ret) = named(declaration)
                .filter(|child| {
                    !matches!(
                        child.kind().to_bytes(),
                        b"function_declarator"
                            | b"identifier"
                            | b"pointer_declarator"
                            | b"reference_declarator"
                    )
                })
                .map(|child| self.ast.parse(Some(child)))
                .find(|&ty| !ty.is_null() && !cbm_type_is_unknown(ty))
            else {
                return;
            };
            match kind {
                b"reference_declarator" => {
                    ret = cbm_type_reference(self.ast.arena.cast(), ret)
                }
                b"pointer_declarator" => ret = self.ast.pointer(ret),
                _ => {}
            }
            let mut qualified = (self.build_qn)(self.ast.native, name);
            if qualified.is_null() {
                return;
            }
            if !self.ast.module.is_null()
                && libc::strchr(qualified, b'.'.into()).is_null()
            {
                qualified = cbm_arena_sprintf(
                    self.ast.arena,
                    c_str(c"%s.%s"),
                    self.ast.module,
                    qualified,
                );
            }
            let namespace = self.namespace.read();
            if !namespace.is_null()
                && !qualified.is_null()
                && libc::strstr(qualified, namespace).is_null()
            {
                qualified = cbm_arena_sprintf(
                    self.ast.arena,
                    c_str(c"%s.%s"),
                    namespace,
                    name,
                );
            }
            if !self.shared_registry
                && cbm_registry_lookup_func(self.ast.registry, qualified)
                    .is_null()
            {
                (self.register)(self.ast.native, qualified, name, ret);
            }
        }
    }

    unsafe fn declaration(&self, node: Node<'_>) {
        // SAFETY: The declaration lends its tree and the class/call callbacks
        // receive nodes from that same tree.
        unsafe {
            let mut has_class = false;
            for item in named(node) {
                if matches!(
                    item.kind().to_bytes(),
                    b"class_specifier" | b"struct_specifier"
                ) {
                    self.visit(self.class, item);
                    has_class = true;
                }
                self.register_declaration(node, item);
            }
            if has_class {
                for declarator in named(node)
                    .filter(|child| child.kind() == c"init_declarator")
                {
                    self.visit(self.call, declarator);
                }
            } else {
                self.visit(self.call, node);
            }
        }
    }

    unsafe fn template(&self, node: Node<'_>) {
        // SAFETY: Native scope and template state live across all recursive calls.
        unsafe {
            let saved = self.in_template.read();
            let names = self.type_params.read();
            let defaults = self.defaults.read();
            let count = self.param_count.read();
            write(self.in_template, true);
            self.visit(self.parse_template, node);
            for child in named(node) {
                self.body_child(child);
            }
            write(self.in_template, saved);
            write(self.type_params, names);
            write(self.defaults, defaults);
            write(self.param_count, count);
        }
    }

    unsafe fn body_child(&self, node: Node<'_>) {
        // SAFETY: C lends the node tree and the resolver's current state.
        unsafe {
            if (self.failed)(self.ast.native.cast_const())
                || node.as_raw().is_null()
            {
                return;
            }
            let kind = node.kind();
            written(node.as_raw(), 1);
            if (self.configured)(self.ast.native, node.as_raw()) {
                return;
            }
            match kind.to_bytes() {
                b"function_definition" => self.visit(self.function, node),
                b"namespace_definition" => self.namespace(node),
                b"class_specifier" | b"struct_specifier" => {
                    self.visit(self.class, node)
                }
                b"declaration" => self.declaration(node),
                b"concept_definition" => {}
                b"template_declaration" => self.template(node),
                kind if container(kind) => {
                    for item in node.children().filter(|item| item.is_named()) {
                        self.body_child(item);
                    }
                }
                _ => self.visit(self.call, node),
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_process_body_child(
    ctx: &Context,
    node: RawNode,
) {
    // SAFETY: C lends the resolver and a node from its live tree.
    unsafe { ctx.body_child(BorrowedNode::from_root(&node)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_process_file_bodies(
    ctx: &Context,
    children: *const RawNode,
    count: u32,
) {
    if count == 0 {
        return;
    }
    // SAFETY: C lends the ordered arena array and its live file tree.
    unsafe {
        let children = slice::from_raw_parts(children, count as usize);
        for child in children {
            if (ctx.failed)(ctx.ast.native.cast_const()) {
                break;
            }
            ctx.bind_file_item(BorrowedNode::from_root(child), 0);
        }
        for child in children {
            if (ctx.failed)(ctx.ast.native.cast_const()) {
                break;
            }
            ctx.body_child(BorrowedNode::from_root(child));
        }
    }
}
