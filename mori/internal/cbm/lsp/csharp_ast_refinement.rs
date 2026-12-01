//! Refine C# field and return types from the file's syntax tree.

use std::collections::HashSet;
use std::ffi::CStr;
use std::ptr;

use crate::csharp_body_bindings::child_kind;
use crate::csharp_expression_types::{
    cbm_cs_expression_view, cbm_cs_function_signature, cbm_cs_node_text,
    cbm_cs_parse_type_node,
};
use crate::csharp_file_bodies::copy_into_arena;
use crate::csharp_registry_definitions::{
    LocalFunctions, cbm_cs_first_local_function, cbm_cs_set_signature,
};
use crate::csharp_type_names::{CSharpContext, Name, name};
use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_sprintf, cbm_arena_strdup};
use crate::php_trait_flatten::cbm_type_func_replace_returns;

const WALK_CAPACITY: usize = 512;

#[repr(C)]
struct LocalTypes {
    _opaque: [u8; 0],
}

unsafe extern "C" {
    fn cbm_cs_set_ast_fields(
        rows: *mut LocalTypes,
        class: Name,
        fields: *const Name,
        types: *const Type,
    );
}

fn owner_declaration(kind: &[u8]) -> bool {
    matches!(
        kind,
        b"class_declaration"
            | b"struct_declaration"
            | b"record_declaration"
            | b"record_struct_declaration"
            | b"interface_declaration"
    )
}

fn push_children<'tree>(
    pending: &mut Vec<BorrowedNode<'tree>>,
    node: BorrowedNode<'tree>,
    mut skip: impl FnMut(&[u8]) -> bool,
) {
    for child in node.children() {
        if pending.len() + 1 >= WALK_CAPACITY {
            break;
        }
        if !skip(child.kind().to_bytes()) {
            pending.push(child);
        }
    }
}

struct Fields<'a> {
    class: &'a CStr,
    rows: Vec<(&'a CStr, Type)>,
}

impl<'a> Fields<'a> {
    fn insert(&mut self, field: &'a CStr, ty: Type) {
        if !self.rows.iter().any(|(existing, _)| *existing == field) {
            self.rows.push((field, ty));
        }
    }
}

struct Refinement {
    ctx: *mut CSharpContext,
    arena: *mut Arena,
    module: Name,
}

// The file lends a live tree, and the context arena retains all inserted data.
impl Refinement {
    unsafe fn new(ctx: *mut CSharpContext) -> Self {
        let state = unsafe { cbm_cs_expression_view(ctx) };
        Self {
            ctx,
            arena: state.arena,
            module: state.module,
        }
    }

    fn text(&self, node: BorrowedNode<'_>) -> Name {
        unsafe { cbm_cs_node_text(self.ctx, node.as_raw()) }
    }

    fn parse(&self, node: Option<BorrowedNode<'_>>) -> Type {
        unsafe {
            node.map_or_else(
                || cbm_type_unknown(),
                |node| cbm_cs_parse_type_node(self.ctx, node.as_raw()),
            )
        }
    }

    fn enclosing(&self, declaration: BorrowedNode<'_>) -> Name {
        let owner = std::iter::successors(declaration.parent(), |parent| {
            parent.parent()
        })
        .find(|parent| owner_declaration(parent.kind().to_bytes()));
        owner.map_or(ptr::null(), |owner| self.owner(owner))
    }

    fn owner(&self, declaration: BorrowedNode<'_>) -> Name {
        let Some(short) = declaration.field(c"name") else {
            return ptr::null();
        };
        let short = self.text(short);
        if short.is_null() {
            return ptr::null();
        }
        unsafe {
            if self.module.is_null() {
                cbm_arena_strdup(self.arena, short)
            } else {
                cbm_arena_sprintf(
                    self.arena,
                    c"%s.%s".as_ptr(),
                    self.module,
                    short,
                )
            }
        }
    }

    fn collect_fields(&self, root: BorrowedNode<'_>, output: *mut LocalTypes) {
        let mut pending = Vec::with_capacity(WALK_CAPACITY);
        pending.push(root);
        let mut fields: Vec<Fields<'_>> = Vec::new();
        while let Some(node) = pending.pop() {
            let kind = node.kind().to_bytes();
            if matches!(
                kind,
                b"field_declaration"
                    | b"event_field_declaration"
                    | b"property_declaration"
            ) {
                let class = self.enclosing(node);
                if let Some(class) = unsafe { name(class) } {
                    let fields = class_fields(&mut fields, class);
                    if kind == b"property_declaration" {
                        if let (Some(ty), Some(field)) =
                            (node.field(c"type"), node.field(c"name"))
                        {
                            self.add_field(fields, field, self.parse(Some(ty)));
                        }
                    } else if let Some(declaration) =
                        child_kind(node, c"variable_declaration")
                    {
                        let ty =
                            self.parse(declaration.field(c"type").or_else(
                                || declaration.named_children().next(),
                            ));
                        for var in declaration
                            .named_children()
                            .filter(|node| node.kind() == c"variable_declarator")
                        {
                            if let Some(field) = child_kind(var, c"identifier")
                                .or_else(|| var.field(c"name"))
                            {
                                self.add_field(fields, field, ty);
                            }
                        }
                    }
                }
            }
            if matches!(
                kind,
                b"record_declaration"
                    | b"record_struct_declaration"
                    | b"class_declaration"
                    | b"struct_declaration"
            ) && let Some(params) = child_kind(node, c"parameter_list")
                && let Some(class) = unsafe { name(self.owner(node)) }
            {
                let fields = class_fields(&mut fields, class);
                for parameter in params
                    .named_children()
                    .filter(|node| node.kind() == c"parameter")
                {
                    if let (Some(ty), Some(field)) =
                        (parameter.field(c"type"), parameter.field(c"name"))
                    {
                        self.add_field(fields, field, self.parse(Some(ty)));
                    }
                }
            }
            push_children(&mut pending, node, |kind| {
                matches!(
                    kind,
                    b"method_declaration"
                        | b"constructor_declaration"
                        | b"destructor_declaration"
                        | b"operator_declaration"
                        | b"indexer_declaration"
                        | b"block"
                )
            });
        }
        for class in fields.into_iter().filter(|class| !class.rows.is_empty()) {
            let (mut names, mut types): (Vec<Name>, Vec<Type>) = class
                .rows
                .into_iter()
                .map(|(name, ty)| (name.as_ptr(), ty))
                .unzip();
            names.push(ptr::null());
            types.push(ptr::null());
            if let (Some(fields), Some(types)) = (
                copy_into_arena(self.arena, &names),
                copy_into_arena(self.arena, &types),
            ) {
                unsafe {
                    cbm_cs_set_ast_fields(
                        output,
                        class.class.as_ptr(),
                        fields,
                        types,
                    )
                };
            }
        }
    }

    fn add_field(
        &self,
        fields: &mut Fields<'_>,
        node: BorrowedNode<'_>,
        ty: Type,
    ) {
        // SAFETY: Node text and parsed types are retained in the file arena.
        unsafe {
            if let Some(field) = name(self.text(node)) {
                fields.insert(
                    field,
                    if ty.is_null() { cbm_type_unknown() } else { ty },
                );
            }
        }
    }

    fn collect_returns(
        &self,
        root: BorrowedNode<'_>,
        output: *mut LocalFunctions,
    ) {
        let mut pending = Vec::with_capacity(WALK_CAPACITY);
        pending.push(root);
        let mut seen = HashSet::new();
        let mut returns = Vec::new();
        while let Some(node) = pending.pop() {
            let kind = node.kind().to_bytes();
            let mut skip_body = true;
            if matches!(
                kind,
                b"method_declaration"
                    | b"property_declaration"
                    | b"indexer_declaration"
            ) {
                let class = self.enclosing(node);
                if class.is_null() {
                    skip_body = false;
                } else {
                    let named = node.field(c"name");
                    let short = if kind == b"indexer_declaration" {
                        c"this[]".as_ptr()
                    } else {
                        named.map_or(ptr::null(), |name| self.text(name))
                    };
                    if !short.is_null()
                        && let Some(syntax) = return_syntax(node, named)
                    {
                        let ty = self.parse(Some(syntax));
                        unsafe {
                            let qualified = cbm_arena_sprintf(
                                self.arena,
                                c"%s.%s".as_ptr(),
                                class,
                                short,
                            );
                            if let Some(qualified) = name(qualified)
                                && !ty.is_null()
                                && seen.insert(qualified)
                            {
                                returns.push((qualified, ty));
                            }
                        }
                    }
                }
            }
            push_children(&mut pending, node, |kind| {
                skip_body
                    && matches!(kind, b"block" | b"arrow_expression_clause")
            });
        }
        for (qualified, ty) in returns {
            unsafe {
                let row =
                    cbm_cs_first_local_function(output, qualified.as_ptr());
                if !row.is_null()
                    && let Some(returns) =
                        copy_into_arena(self.arena, &[ty, ptr::null()])
                {
                    let old = cbm_cs_function_signature(row);
                    cbm_cs_set_signature(
                        row,
                        cbm_type_func_replace_returns(
                            self.arena.cast(),
                            old,
                            returns,
                        ),
                    );
                }
            }
        }
    }
}

fn class_fields<'a, 'b>(
    table: &'b mut Vec<Fields<'a>>,
    class: &'a CStr,
) -> &'b mut Fields<'a> {
    if let Some(index) =
        table.iter().position(|existing| existing.class == class)
    {
        return &mut table[index];
    }
    table.push(Fields {
        class,
        rows: Vec::new(),
    });
    table.last_mut().expect("field list was just inserted")
}

fn return_syntax<'tree>(
    declaration: BorrowedNode<'tree>,
    name: Option<BorrowedNode<'tree>>,
) -> Option<BorrowedNode<'tree>> {
    declaration.field(c"type").or_else(|| {
        for child in declaration.named_children() {
            let kind = child.kind().to_bytes();
            if matches!(
                kind,
                b"modifier" | b"attribute_list" | b"type_parameter_list"
            ) || name.is_some_and(|name| child.same_as(name))
            {
                continue;
            }
            if matches!(
                kind,
                b"parameter_list"
                    | b"block"
                    | b"arrow_expression_clause"
                    | b"type_parameter_constraints_clause"
            ) {
                return None;
            }
            return Some(child);
        }
        None
    })
}

/// C lends the context, its root node, and a writable registry index for field rows.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_cs_patch_ast_fields(
    ctx: *mut CSharpContext,
    root: &RawNode,
    rows: *mut LocalTypes,
) {
    unsafe {
        Refinement::new(ctx).collect_fields(BorrowedNode::from_root(root), rows)
    };
}

/// C lends the context, its root node, and a writable registry index for method rows.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_cs_patch_ast_returns(
    ctx: *mut CSharpContext,
    root: &RawNode,
    rows: *mut LocalFunctions,
) {
    unsafe {
        Refinement::new(ctx).collect_returns(BorrowedNode::from_root(root), rows)
    };
}
