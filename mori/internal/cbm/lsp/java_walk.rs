//! Walk Java packages, imports, and top-level and nested declarations.

use std::ffi::{CStr, c_char, c_int};
use std::ptr::{copy_nonoverlapping, null};

use crate::go_eval::native::{Type, cbm_type_slice, cbm_type_unknown};
use crate::java_expression::{Action, cbm_java_eval_expression_action};
use crate::java_method::cbm_java_method_receiver;
use crate::java_statement::{
    Scope, cbm_scope_bind, cbm_scope_push, process_block,
};
use crate::java_type_name::cbm_arena_strdup;
use crate::java_type_node::{
    JavaContext, cbm_arena_sprintf, cbm_ffi_mark_written,
    cbm_java_type_node_text,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_alloc};

#[repr(C)]
pub(crate) struct WalkView {
    pub(crate) arena: *mut Arena,
    pub(crate) module_qn: *const c_char,
    scope: *mut Scope,
    package: *mut *const c_char,
    method: *mut *const c_char,
    pub(crate) class: *mut *const c_char,
    superclass: *mut *const c_char,
    class_short: *mut *const c_char,
}

// Matches CBM_JAVA_IMPORT_* in java_lsp.h.
#[repr(i32)]
pub(crate) enum ImportKind {
    Type,
    Static,
    OnDemand,
    StaticOnDemand,
}

#[repr(C)]
struct EnclosingClasses {
    arena: *mut Arena,
    names: *mut *mut *const c_char,
    depth: *mut c_int,
    capacity: *mut c_int,
}

unsafe extern "C" {
    pub(crate) fn java_lsp_add_import(
        ctx: *mut JavaContext,
        local: *const c_char,
        target: *const c_char,
        kind: c_int,
    );
    fn cbm_java_walk_view(ctx: *mut JavaContext) -> WalkView;
    fn cbm_java_enclosing_classes(ctx: *mut JavaContext) -> EnclosingClasses;
}

/// # Safety
/// The native context owns the initialized stack. The class name is borrowed
/// for as long as it remains on the stack.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_push_enclosing_class(
    ctx: *mut JavaContext,
    class: *const c_char,
) {
    // SAFETY: Native stack storage and the context slots remain live. A
    // grown array is distinct from the old arena allocation.
    unsafe {
        let stack = cbm_java_enclosing_classes(ctx);
        let depth = *stack.depth as usize;
        let capacity = *stack.capacity;
        if depth >= capacity as usize {
            let new_capacity = if capacity == 0 {
                8
            } else {
                let Some(doubled) = capacity.checked_mul(2) else {
                    return;
                };
                doubled
            };
            let entry_size = size_of::<*const c_char>();
            let names =
                cbm_arena_alloc(stack.arena, new_capacity as usize * entry_size)
                    .cast::<*const c_char>();
            if names.is_null() {
                return;
            }
            if depth != 0 {
                copy_nonoverlapping(*stack.names, names, depth);
                cbm_ffi_mark_written(names.cast(), depth * entry_size);
            }
            *stack.names = names;
            *stack.capacity = new_capacity;
        }
        let slot = (*stack.names).add(depth);
        *slot = class;
        cbm_ffi_mark_written(slot.cast(), size_of::<*const c_char>());
        *stack.depth += 1;
    }
}

/// # Safety
/// The native context and its stack remain live.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_pop_enclosing_class(ctx: *mut JavaContext) {
    // SAFETY: The context owns the depth slot.
    unsafe {
        let stack = cbm_java_enclosing_classes(ctx);
        if *stack.depth > 0 {
            *stack.depth -= 1;
        }
    }
}

fn is_type_declaration(kind: &CStr) -> bool {
    matches!(
        kind.to_bytes(),
        b"class_declaration"
            | b"interface_declaration"
            | b"enum_declaration"
            | b"record_declaration"
            | b"annotation_type_declaration"
    )
}

fn type_body(node: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    let body = node.field(c"body")?;
    if body.kind() == c"enum_body" {
        // Enum member declarations follow the constants in a separate node.
        return Some(
            body.named_children()
                .find(|child| child.kind() == c"enum_body_declarations")
                .unwrap_or(body),
        );
    }
    Some(body)
}

pub(crate) struct LocalClassWalk {
    pub(crate) ctx: *mut JavaContext,
    pub(crate) arena: *mut Arena,
    pub(crate) enclosing_class: *mut *const c_char,
    pub(crate) module: *const c_char,
}

pub(crate) fn is_local_class(kind: &CStr) -> bool {
    matches!(
        kind.to_bytes(),
        b"class_declaration"
            | b"interface_declaration"
            | b"enum_declaration"
            | b"record_declaration"
    )
}

impl LocalClassWalk {
    /// # Safety
    ///
    /// The context, arena, class slot, and nodes stay live through the visit.
    pub(crate) unsafe fn visit<'tree>(
        &self,
        node: BorrowedNode<'tree>,
        parent: *const c_char,
        visit_member: &mut impl FnMut(BorrowedNode<'tree>, &CStr, *const c_char),
    ) {
        if !is_local_class(node.kind()) {
            return;
        }
        let Some(name) = node.field(c"name") else {
            return;
        };
        // SAFETY: All names are native arena strings. The class slot stays
        // raw while member visitors and type parsing borrow the context.
        unsafe {
            let name = cbm_java_type_node_text(self.ctx, name.as_raw());
            if name.is_null() {
                return;
            }
            let prefix = if !parent.is_null() {
                parent
            } else if !self.module.is_null() && *self.module != 0 {
                self.module
            } else {
                null()
            };
            let class = if prefix.is_null() {
                cbm_arena_strdup(self.arena, name)
            } else {
                cbm_arena_sprintf(
                    self.arena.cast(),
                    c"%s.%s".as_ptr(),
                    prefix,
                    name,
                )
            };
            let Some(body) = type_body(node) else {
                return;
            };
            if class.is_null() {
                return;
            }
            let saved = *self.enclosing_class;
            *self.enclosing_class = class;
            cbm_java_push_enclosing_class(self.ctx, class);
            for child in body.named_children() {
                let kind = child.kind();
                if is_local_class(kind) {
                    self.visit(child, class, visit_member);
                } else {
                    visit_member(child, kind, class);
                }
            }
            cbm_java_pop_enclosing_class(self.ctx);
            *self.enclosing_class = saved;
        }
    }
}

struct Walk<'a> {
    ctx: *mut JavaContext,
    view: &'a WalkView,
}

impl Walk<'_> {
    fn text(&self, node: BorrowedNode<'_>) -> *const c_char {
        // SAFETY: The walk borrows the live context and its source tree.
        unsafe { cbm_java_type_node_text(self.ctx, node.as_raw()) }
    }

    fn parse_type(&self, node: Option<BorrowedNode<'_>>) -> Type {
        // SAFETY: A present node borrows the source tree for this walk.
        unsafe {
            node.map_or_else(
                || cbm_type_unknown(),
                |child| {
                    cbm_java_eval_expression_action(
                        self.ctx,
                        child.as_raw(),
                        Action::ParseType as c_int,
                    )
                },
            )
        }
    }

    fn bind(&self, declaration: BorrowedNode<'_>, ty: Type) {
        if let Some(name) = declaration.field(c"name") {
            let name = self.text(name);
            if !name.is_null() {
                // SAFETY: C keeps the scope slot and the arena live. The
                // name and type belong to the arena or are static.
                unsafe { cbm_scope_bind(*self.view.scope, name, ty) };
            }
        }
    }

    fn import(&self, node: BorrowedNode<'_>) {
        let mut is_static = false;
        let mut on_demand = false;
        let mut path = null();
        for child in node.children() {
            if child.is_named() {
                match child.kind().to_bytes() {
                    b"asterisk" => on_demand = true,
                    b"scoped_identifier" | b"identifier" => {
                        path = self.text(child)
                    }
                    _ => {}
                }
            } else {
                let token = self.text(child);
                if !token.is_null() {
                    // SAFETY: Non-null node text is a terminated arena string.
                    match unsafe { CStr::from_ptr(token) }.to_bytes() {
                        b"static" => is_static = true,
                        b"*" | b"asterisk" => on_demand = true,
                        _ => {}
                    }
                }
            }
        }
        if path.is_null() {
            return;
        }
        let kind = match (is_static, on_demand) {
            (false, false) => ImportKind::Type,
            (true, false) => ImportKind::Static,
            (false, true) => ImportKind::OnDemand,
            (true, true) => ImportKind::StaticOnDemand,
        };
        // SAFETY: The path is an arena string and the local suffix points
        // into that string. The native import table copies both.
        unsafe {
            let local = if on_demand {
                c"*".as_ptr()
            } else {
                CStr::from_ptr(path)
                    .to_bytes()
                    .iter()
                    .rposition(|&byte| byte == b'.')
                    .map_or(path, |dot| path.add(dot + 1))
            };
            java_lsp_add_import(self.ctx, local, path, kind as c_int);
        }
    }

    fn field(&self, node: BorrowedNode<'_>) {
        let ty = self.parse_type(node.field(c"type"));
        for child in node
            .named_children()
            .filter(|child| child.kind() == c"variable_declarator")
        {
            self.bind(child, ty);
        }
    }

    fn block(&self, node: BorrowedNode<'_>) {
        // SAFETY: The block belongs to this walk's tree and the scope slot
        // stays live through statement and resolver callbacks.
        unsafe {
            process_block(
                self.ctx,
                self.view.arena,
                self.view.scope,
                node.as_raw(),
            );
        }
    }

    fn callable(&self, node: BorrowedNode<'_>, constructor: bool) {
        let name = node.field(c"name").map_or(null(), |name| self.text(name));
        let name = if name.is_null() {
            if !constructor {
                return;
            }
            c"<init>".as_ptr()
        } else {
            name
        };
        let view = self.view;
        // SAFETY: The enclosing class belongs to the live arena. Slots are
        // raw because block callbacks may read or write the native context.
        unsafe {
            let method = cbm_arena_sprintf(
                view.arena.cast(),
                c"%s.%s".as_ptr(),
                *view.class,
                name,
            );
            let saved_method = *view.method;
            let saved_class = *view.class;
            let saved_superclass = *view.superclass;
            let saved_scope = *view.scope;
            *view.method = method;
            *view.scope = cbm_scope_push(view.arena, saved_scope);
            if let Some(parameters) = node.field(c"parameters") {
                for parameter in parameters.named_children() {
                    let kind = parameter.kind().to_bytes();
                    if kind != b"formal_parameter"
                        && (constructor
                            || !matches!(
                                kind,
                                b"spread_parameter" | b"receiver_parameter"
                            ))
                    {
                        continue;
                    }
                    let Some(name_node) = parameter.field(c"name") else {
                        continue;
                    };
                    let name = self.text(name_node);
                    if name.is_null() {
                        continue;
                    }
                    let mut ty = self.parse_type(parameter.field(c"type"));
                    if kind == b"spread_parameter" && !ty.is_null() {
                        ty = cbm_type_slice(view.arena.cast(), ty);
                    }
                    cbm_scope_bind(*view.scope, name, ty);
                }
            }
            if let Some(body) = node.field(c"body") {
                self.block(body);
            }
            *view.scope = saved_scope;
            *view.method = saved_method;
            *view.class = saved_class;
            *view.superclass = saved_superclass;
        }
    }

    fn class(&self, node: BorrowedNode<'_>) {
        let Some(name) = node.field(c"name") else {
            return;
        };
        let name = self.text(name);
        if name.is_null() {
            return;
        }
        let view = self.view;
        // SAFETY: Names and arena live through the walk. Class and scope
        // slots can be accessed by native callbacks during nested visits.
        unsafe {
            let parent = *view.class;
            let prefix = if parent.is_null() {
                view.module_qn
            } else {
                parent
            };
            let class = if prefix.is_null() || (parent.is_null() && *prefix == 0)
            {
                cbm_arena_strdup(view.arena, name).cast_const()
            } else {
                cbm_arena_sprintf(
                    view.arena.cast(),
                    c"%s.%s".as_ptr(),
                    prefix,
                    name,
                )
            };
            let superclass =
                node.field(c"superclass").map_or(null(), |clause| {
                    let ty = self.parse_type(Some(
                        clause.named_children().next().unwrap_or(clause),
                    ));
                    cbm_java_method_receiver(ty).qn
                });
            let superclass = if superclass.is_null() {
                c"java.lang.Object".as_ptr()
            } else {
                superclass
            };
            let saved_superclass = *view.superclass;
            let saved_short = *view.class_short;
            cbm_java_push_enclosing_class(self.ctx, class);
            *view.class = class;
            *view.superclass = superclass;
            *view.class_short = name;
            if let Some(body) = type_body(node) {
                let saved_scope = *view.scope;
                *view.scope = cbm_scope_push(view.arena, saved_scope);
                for child in body
                    .named_children()
                    .filter(|child| child.kind() == c"field_declaration")
                {
                    self.field(child);
                }
                for child in body.named_children() {
                    let kind = child.kind();
                    match kind.to_bytes() {
                        b"method_declaration" => self.callable(child, false),
                        b"constructor_declaration" => self.callable(child, true),
                        b"static_initializer" => {
                            if let Some(block) = child.named_children().next() {
                                self.block(block);
                            }
                        }
                        _ if is_type_declaration(kind) => self.class(child),
                        _ => {}
                    }
                }
                *view.scope = saved_scope;
            }
            cbm_java_pop_enclosing_class(self.ctx);
            *view.class = parent;
            *view.superclass = saved_superclass;
            *view.class_short = saved_short;
        }
    }
}

/// # Safety
///
/// C supplies a live file context, its arena and context field slots, and
/// the root of the live tree for that context's source.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_java_walk_file(
    ctx: *mut JavaContext,
    view: &WalkView,
    root: &RawNode,
) {
    // SAFETY: Nodes and context slots remain live across the two passes.
    unsafe {
        let root = BorrowedNode::from_root(root);
        let walk = Walk { ctx, view };
        for node in root.named_children() {
            match node.kind().to_bytes() {
                b"package_declaration" => {
                    if let Some(package) = node.named_children().next() {
                        *view.package = walk.text(package);
                    }
                }
                b"import_declaration" => walk.import(node),
                _ => {}
            }
        }
        for node in root
            .named_children()
            .filter(|node| is_type_declaration(node.kind()))
        {
            walk.class(node);
        }
    }
}

/// # Safety
///
/// The context and source tree remain live for the entire walk.
pub(crate) unsafe fn process_file_root(ctx: *mut JavaContext, root: &RawNode) {
    if !root.is_null() {
        // SAFETY: The native context owns every slot in the view.
        unsafe { cbm_java_walk_file(ctx, &cbm_java_walk_view(ctx), root) };
    }
}

/// # Safety
///
/// The context and source tree remain live for the entire walk.
#[unsafe(no_mangle)]
unsafe extern "C" fn java_lsp_process_file(
    ctx: *mut JavaContext,
    root: RawNode,
) {
    // SAFETY: The tree remains live while the node is borrowed.
    unsafe { process_file_root(ctx, &root) };
}
