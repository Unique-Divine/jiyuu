//! Type syntax and expression typing for the C# resolver.

use std::ffi::{CStr, c_int, c_void};
use std::{mem, ptr};

use crate::csharp_member_lookup::{
    cbm_cs_lookup_extension, cbm_cs_lookup_method,
    cbm_cs_lookup_using_static_method,
};
use crate::csharp_type_names::{
    CSharpContext, Name, cbm_cs_predefined_alias, cbm_cs_resolve_type_name,
    cbm_cs_strip_generic_args, cs_namespace_qn, name,
};
use crate::go_eval::native::{
    TYPE_FUNC, TYPE_NAMED, TYPE_PARAM, Type, cbm_type_builtin, cbm_type_named,
    cbm_type_unknown, view_template,
};
use crate::native_scope::{Scope, cbm_scope_lookup};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, RegisteredType, TypeRegistry, cbm_arena_alloc,
    cbm_arena_sprintf, cbm_registry_lookup_func, cbm_registry_lookup_type,
};
use crate::rust_rustdoc::cbm_type_reference;
use crate::ts_type_text::ffi::{cbm_type_template, cbm_type_tuple};

const EVAL_LIMIT: c_int = 64;

#[repr(C)]
pub(crate) struct ExpressionView {
    pub(crate) arena: *mut Arena,
    pub(crate) registry: *const TypeRegistry,
    pub(crate) scope: *const Scope,
    pub(crate) enclosing_class: Name,
    pub(crate) enclosing_base: Name,
    pub(crate) module: Name,
    depth: c_int,
}

#[repr(C)]
struct TypeMembers {
    qualified: Name,
    fields: *const Name,
    field_types: *const Type,
    params: *const Name,
}

unsafe extern "C" {
    pub(crate) fn cbm_cs_expression_view(
        ctx: *const CSharpContext,
    ) -> ExpressionView;
    pub(crate) fn cbm_cs_node_text(
        ctx: *mut CSharpContext,
        node: &RawNode,
    ) -> Name;
    fn cbm_cs_type_members(row: *const RegisteredType) -> TypeMembers;
    pub(crate) fn cbm_cs_function_signature(row: *const RegisteredFunc) -> Type;
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
}

/// Strings and pointer arrays may be null. A non-null array is terminated.
unsafe fn names<'a>(mut cursor: *const Name) -> impl Iterator<Item = &'a CStr> {
    std::iter::from_fn(move || unsafe {
        let item = name(*cursor.as_ref()?)?;
        cursor = cursor.add(1);
        Some(item)
    })
}

/// The native arena owns the terminated array. The iterator produces at most `capacity` types.
unsafe fn type_array(
    arena: *mut Arena,
    capacity: usize,
    types: impl IntoIterator<Item = Type>,
) -> Option<(*const Type, c_int)> {
    let bytes = mem::size_of::<Type>() * (capacity + 1);
    // SAFETY: This allocation holds the promised number of types and the terminator.
    unsafe {
        let out = cbm_arena_alloc(arena, bytes).cast::<Type>();
        if out.is_null() {
            return None;
        }
        let mut count = 0;
        for item in types.into_iter().take(capacity) {
            out.add(count).write(item);
            count += 1;
        }
        out.add(count).write(ptr::null());
        cbm_ffi_mark_written(out.cast(), mem::size_of::<Type>() * (count + 1));
        Some((out, count as c_int))
    }
}

/// The type and its nullable argument array remain live for the borrow.
unsafe fn type_args(mut cursor: *const Type) -> impl Iterator<Item = Type> {
    std::iter::from_fn(move || unsafe {
        let item = *cursor.as_ref()?;
        if item.is_null() {
            return None;
        }
        cursor = cursor.add(1);
        Some(item)
    })
}

/// The type remains live through the lookup of its qualified name.
pub(crate) unsafe fn type_name(ty: Type) -> Name {
    unsafe {
        if let Some(ty) = ty.as_ref()
            && ty.kind == TYPE_NAMED
        {
            return ty.data.name;
        }
        view_template(ty).map_or(ptr::null(), |template| template.name)
    }
}

/// The row belongs to a live native registry.
unsafe fn return_type(row: *const RegisteredFunc) -> Option<Type> {
    unsafe {
        if row.is_null() {
            return None;
        }
        let signature = cbm_cs_function_signature(row).as_ref()?;
        if signature.kind != TYPE_FUNC {
            return None;
        }
        type_args(signature.data.signature.returns).next()
    }
}

impl TypeMembers {
    /// A field name without a type is still a hit for an implicit `this` lookup.
    unsafe fn field(&self, field: &CStr) -> Option<Type> {
        unsafe {
            let index = names(self.fields).position(|name| name == field)?;
            Some(if self.field_types.is_null() {
                ptr::null()
            } else {
                *self.field_types.add(index)
            })
        }
    }
}

/// Type parameters and arguments are terminated arrays in a live arena.
unsafe fn substitute(
    arena: *mut Arena,
    ty: Type,
    params: *const Name,
    args: *const Type,
) -> Type {
    if params.is_null() || args.is_null() {
        return ty;
    }
    unsafe {
        let Some(value) = ty.as_ref() else {
            return ty;
        };
        if matches!(value.kind, TYPE_NAMED | TYPE_PARAM) {
            if let Some(parameter) = name(value.data.name) {
                return names(params)
                    .zip(type_args(args))
                    .find_map(|(key, arg)| (key == parameter).then_some(arg))
                    .unwrap_or(ty);
            }
            return ty;
        }
        let Some(template) =
            view_template(ty).filter(|template| !template.args.is_null())
        else {
            return ty;
        };
        let count = type_args(template.args).count();
        let replaced = type_args(template.args)
            .map(|arg| substitute(arena, arg, params, args));
        type_array(arena, count, replaced).map_or(ty, |(args, count)| {
            cbm_type_template(arena.cast(), template.name, args, count)
        })
    }
}

unsafe fn task_result(ty: Type) -> Type {
    unsafe {
        if ty.is_null() {
            return cbm_type_unknown();
        }
        let task = |name: Option<&[u8]>| {
            matches!(
                name,
                Some(
                    b"System.Threading.Tasks.Task"
                        | b"System.Threading.Tasks.ValueTask"
                )
            )
        };
        if let Some(template) = view_template(ty) {
            if task(name(template.name).map(CStr::to_bytes)) {
                return type_args(template.args).next().unwrap_or(ty);
            }
        } else if (*ty).kind == TYPE_NAMED
            && task(name((*ty).data.name).map(CStr::to_bytes))
        {
            return cbm_type_unknown();
        }
        ty
    }
}

/// The native caller lends any non-null type and its argument array.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_cs_unwrap_nullable(ty: Type) -> Type {
    unsafe {
        view_template(ty)
            .filter(|template| name(template.name) == Some(c"System.Nullable"))
            .and_then(|template| type_args(template.args).next())
            .unwrap_or(ty)
    }
}

fn primary_type(node: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    node.field(c"type").or_else(|| node.named_children().next())
}

pub(crate) fn member_parts(
    node: BorrowedNode<'_>,
) -> (Option<BorrowedNode<'_>>, Option<BorrowedNode<'_>>) {
    let receiver = node
        .field(c"expression")
        .or_else(|| node.named_children().next());
    let name = node.field(c"name").or_else(|| {
        node.named_children()
            .filter(|child| {
                matches!(
                    child.kind().to_bytes(),
                    b"identifier" | b"generic_name"
                )
            })
            .last()
    });
    (receiver, name)
}

struct Evaluator {
    ctx: *mut CSharpContext,
    view: ExpressionView,
}

// All methods borrow live file state, native registry rows, and the caller's tree.
impl Evaluator {
    fn text(&self, node: BorrowedNode<'_>) -> Name {
        unsafe { cbm_cs_node_text(self.ctx, node.as_raw()) }
    }

    fn named(&self, name: Name) -> Type {
        unsafe {
            if name.is_null() {
                cbm_type_unknown()
            } else {
                cbm_type_named(self.view.arena.cast(), name)
            }
        }
    }

    fn array(&self, element: Type) -> Type {
        let args = [element, ptr::null()];
        unsafe {
            cbm_ffi_mark_written(args.as_ptr().cast(), mem::size_of_val(&args));
            cbm_type_template(
                self.view.arena.cast(),
                c"System.Array".as_ptr(),
                args.as_ptr(),
                1,
            )
        }
    }

    fn parse(&self, node: Option<BorrowedNode<'_>>) -> Type {
        unsafe {
            let Some(node) = node else {
                return cbm_type_unknown();
            };
            let arena = self.view.arena;
            match node.kind().to_bytes() {
                b"predefined_type" => {
                    let text = self.text(node);
                    if text.is_null() {
                        return cbm_type_unknown();
                    }
                    let alias = cbm_cs_predefined_alias(text);
                    if alias.is_null() {
                        cbm_type_builtin(arena.cast(), text)
                    } else {
                        self.named(alias)
                    }
                }
                b"nullable_type" | b"pointer_type" => {
                    self.parse(primary_type(node))
                }
                b"array_type" => self.array(self.parse(primary_type(node))),
                b"ref_type" => cbm_type_reference(
                    arena.cast(),
                    self.parse(primary_type(node)),
                ),
                b"tuple_type" => {
                    let elements = node
                        .named_children()
                        .filter(|child| child.kind() == c"tuple_element");
                    let types = elements
                        .map(|element| self.parse(primary_type(element)));
                    type_array(arena, node.child_count() as usize, types)
                        .map_or_else(
                            || cbm_type_unknown(),
                            |(args, count)| {
                                cbm_type_tuple(arena.cast(), args, count)
                            },
                        )
                }
                b"generic_name" => {
                    let Some(base) = node.field(c"name").or_else(|| {
                        node.indexed_children()
                            .find(|child| child.kind() == c"identifier")
                    }) else {
                        return cbm_type_unknown();
                    };
                    let resolved =
                        cbm_cs_resolve_type_name(self.ctx, self.text(base));
                    if resolved.is_null() {
                        return cbm_type_unknown();
                    }
                    let Some(arguments) =
                        node.field(c"type_arguments").or_else(|| {
                            node.indexed_children().find(|child| {
                                child.kind() == c"type_argument_list"
                            })
                        })
                    else {
                        return self.named(resolved);
                    };
                    let types = arguments
                        .named_children()
                        .map(|arg| self.parse(Some(arg)));
                    type_array(arena, arguments.child_count() as usize, types)
                        .map_or_else(
                            || self.named(resolved),
                            |(args, count)| {
                                cbm_type_template(
                                    arena.cast(),
                                    resolved,
                                    args,
                                    count,
                                )
                            },
                        )
                }
                b"implicit_type" | b"var" => cbm_type_unknown(),
                _ => {
                    let resolved =
                        cbm_cs_resolve_type_name(self.ctx, self.text(node));
                    if resolved.is_null() {
                        return cbm_type_unknown();
                    }
                    let builtin = cbm_cs_predefined_alias(resolved);
                    self.named(if builtin.is_null() {
                        resolved
                    } else {
                        builtin
                    })
                }
            }
        }
    }

    fn members(&self, qualified: Name) -> Option<TypeMembers> {
        unsafe {
            let row = cbm_registry_lookup_type(self.view.registry, qualified);
            (!row.is_null()).then(|| cbm_cs_type_members(row))
        }
    }

    fn identifier(&self, node: BorrowedNode<'_>) -> Type {
        unsafe {
            let text = self.text(node);
            let Some(key) = name(text) else {
                return cbm_type_unknown();
            };
            let bound = cbm_scope_lookup(self.view.scope, text);
            if bound.as_ref().is_some_and(|ty| ty.kind != 0) {
                return bound;
            }
            if let Some(members) = self.members(self.view.enclosing_class)
                && let Some(field) = members.field(key)
            {
                return if field.is_null() {
                    cbm_type_unknown()
                } else {
                    field
                };
            }
            let resolved = cbm_cs_resolve_type_name(self.ctx, text);
            self.members(resolved).map_or_else(
                || cbm_type_unknown(),
                |members| self.named(members.qualified),
            )
        }
    }

    fn substitute_receiver(
        &self,
        ty: Type,
        receiver: Type,
        members: Option<&TypeMembers>,
    ) -> Type {
        unsafe {
            if let Some(template) = view_template(receiver)
                && let Some(members) = members
            {
                return substitute(
                    self.view.arena,
                    ty,
                    members.params,
                    template.args,
                );
            }
            ty
        }
    }

    fn invocation(&self, call: BorrowedNode<'_>, depth: c_int) -> Type {
        unsafe {
            let Some(function) = call.field(c"function").or_else(|| {
                call.named_children()
                    .find(|child| child.kind() != c"argument_list")
            }) else {
                return cbm_type_unknown();
            };
            match function.kind().to_bytes() {
                b"member_access_expression"
                | b"conditional_access_expression" => {
                    let (receiver, method) = member_parts(function);
                    let Some(method) = method else {
                        return cbm_type_unknown();
                    };
                    let method = cbm_cs_strip_generic_args(
                        self.view.arena,
                        self.text(method),
                    );
                    let receiver =
                        cbm_cs_unwrap_nullable(self.eval(receiver, depth));
                    let qualified = type_name(receiver);
                    if qualified.is_null() || method.is_null() {
                        return cbm_type_unknown();
                    }
                    let mut row =
                        cbm_cs_lookup_method(self.ctx, qualified, method);
                    if row.is_null() {
                        row =
                            cbm_cs_lookup_extension(self.ctx, qualified, method);
                    }
                    return_type(row).map_or_else(
                        || cbm_type_unknown(),
                        |ty| {
                            let members = view_template(receiver)
                                .and_then(|_| self.members(qualified));
                            self.substitute_receiver(
                                ty,
                                receiver,
                                members.as_ref(),
                            )
                        },
                    )
                }
                b"identifier" | b"generic_name" => {
                    let bare = cbm_cs_strip_generic_args(
                        self.view.arena,
                        self.text(function),
                    );
                    let Some(method) = name(bare) else {
                        return cbm_type_unknown();
                    };
                    match method.to_bytes() {
                        b"nameof" => {
                            return self.named(c"System.String".as_ptr());
                        }
                        b"typeof" => return self.named(c"System.Type".as_ptr()),
                        _ => {}
                    }
                    let own = cbm_cs_lookup_method(
                        self.ctx,
                        self.view.enclosing_class,
                        bare,
                    );
                    if let Some(ty) = return_type(own) {
                        return ty;
                    }
                    if let Some(namespace) = name(cs_namespace_qn(self.ctx))
                        .filter(|ns| !ns.is_empty())
                    {
                        let qualified = cbm_arena_sprintf(
                            self.view.arena,
                            c"%s.%s".as_ptr(),
                            namespace.as_ptr(),
                            bare,
                        );
                        let row = cbm_registry_lookup_func(
                            self.view.registry,
                            qualified,
                        );
                        if let Some(ty) = return_type(row) {
                            return ty;
                        }
                    }
                    let mut ambiguous = false;
                    let row = cbm_cs_lookup_using_static_method(
                        self.ctx,
                        bare,
                        &mut ambiguous,
                    );
                    if ambiguous {
                        return cbm_type_unknown();
                    }
                    return_type(row).unwrap_or_else(|| cbm_type_unknown())
                }
                _ => cbm_type_unknown(),
            }
        }
    }

    fn member_access(&self, node: BorrowedNode<'_>, depth: c_int) -> Type {
        unsafe {
            let (Some(object), Some(member)) = member_parts(node) else {
                return cbm_type_unknown();
            };
            let bare =
                cbm_cs_strip_generic_args(self.view.arena, self.text(member));
            let Some(field) = name(bare) else {
                return cbm_type_unknown();
            };
            let static_type =
                cbm_cs_resolve_type_name(self.ctx, self.text(object));
            if let Some(members) = self.members(static_type) {
                if let Some(ty) = members.field(field).filter(|ty| !ty.is_null())
                {
                    return ty;
                }
                if let Some(ty) = return_type(cbm_cs_lookup_method(
                    self.ctx,
                    static_type,
                    bare,
                )) {
                    return ty;
                }
            }

            let receiver =
                cbm_cs_unwrap_nullable(self.eval(Some(object), depth));
            let qualified = type_name(receiver);
            if qualified.is_null() {
                return cbm_type_unknown();
            }
            let members = self.members(qualified);
            let ty = members
                .as_ref()
                .and_then(|members| members.field(field))
                .filter(|ty| !ty.is_null())
                .or_else(|| {
                    return_type(cbm_cs_lookup_method(self.ctx, qualified, bare))
                });
            ty.map_or_else(
                || cbm_type_unknown(),
                |ty| self.substitute_receiver(ty, receiver, members.as_ref()),
            )
        }
    }

    fn eval(&self, node: Option<BorrowedNode<'_>>, depth: c_int) -> Type {
        unsafe {
            let Some(node) = node.filter(|_| depth < EVAL_LIMIT) else {
                return cbm_type_unknown();
            };
            let depth = depth + 1;
            let ty = match node.kind().to_bytes() {
                b"identifier" => self.identifier(node),
                b"this_expression" | b"this" => {
                    self.named(self.view.enclosing_class)
                }
                b"base_expression" | b"base" => {
                    self.named(self.view.enclosing_base)
                }
                b"invocation_expression" => self.invocation(node, depth),
                b"member_access_expression"
                | b"conditional_access_expression" => {
                    self.member_access(node, depth)
                }
                b"object_creation_expression" => {
                    self.parse(node.field(c"type").or_else(|| {
                        node.named_children().find(|child| {
                            !matches!(
                                child.kind().to_bytes(),
                                b"argument_list" | b"initializer_expression"
                            )
                        })
                    }))
                }
                b"string_literal"
                | b"verbatim_string_literal"
                | b"interpolated_string_expression"
                | b"raw_string_literal"
                | b"nameof_expression" => self.named(c"System.String".as_ptr()),
                b"character_literal" => self.named(c"System.Char".as_ptr()),
                b"integer_literal" => self.named(c"System.Int32".as_ptr()),
                b"real_literal" => self.named(c"System.Double".as_ptr()),
                b"boolean_literal"
                | b"is_expression"
                | b"is_pattern_expression" => {
                    self.named(c"System.Boolean".as_ptr())
                }
                b"typeof_expression" => self.named(c"System.Type".as_ptr()),
                b"parenthesized_expression"
                | b"checked_expression"
                | b"unchecked_expression" => {
                    self.eval(node.named_children().next(), depth)
                }
                b"cast_expression" | b"default_expression" => {
                    self.parse(node.field(c"type"))
                }
                b"as_expression" => self.parse(
                    node.field(c"right")
                        .or_else(|| node.named_children().last()),
                ),
                b"await_expression" => node.named_children().next().map_or_else(
                    || cbm_type_unknown(),
                    |inner| task_result(self.eval(Some(inner), depth)),
                ),
                b"binary_expression"
                | b"prefix_unary_expression"
                | b"postfix_unary_expression" => {
                    let operator = node
                        .field(c"operator")
                        .and_then(|op| name(self.text(op)));
                    if matches!(
                        operator.map(CStr::to_bytes),
                        Some(
                            b"=="
                                | b"!="
                                | b"<"
                                | b">"
                                | b"<="
                                | b">="
                                | b"&&"
                                | b"||"
                                | b"!"
                        )
                    ) {
                        self.named(c"System.Boolean".as_ptr())
                    } else {
                        self.eval(
                            node.field(c"left")
                                .or_else(|| node.named_children().next()),
                            depth,
                        )
                    }
                }
                b"assignment_expression" => {
                    self.eval(node.field(c"right"), depth)
                }
                b"conditional_expression" | b"switch_expression" => {
                    if let Some(branch) = node
                        .field(c"consequence")
                        .or_else(|| node.field(c"alternative"))
                    {
                        self.eval(Some(branch), depth)
                    } else {
                        node.named_children()
                            .map(|child| self.eval(Some(child), depth))
                            .find(|ty| {
                                ty.as_ref().is_some_and(|ty| ty.kind != 0)
                            })
                            .unwrap_or_else(|| cbm_type_unknown())
                    }
                }
                b"tuple_expression" => {
                    let types = node
                        .named_children()
                        .map(|child| self.eval(Some(child), depth));
                    type_array(
                        self.view.arena,
                        node.child_count() as usize,
                        types,
                    )
                    .map_or_else(
                        || cbm_type_unknown(),
                        |(args, count)| {
                            cbm_type_tuple(self.view.arena.cast(), args, count)
                        },
                    )
                }
                b"element_access_expression" => {
                    let object = node
                        .field(c"expression")
                        .or_else(|| node.named_children().next());
                    let receiver = self.eval(object, depth);
                    view_template(receiver)
                        .and_then(|template| {
                            type_args(template.args).take(2).last()
                        })
                        .unwrap_or_else(|| cbm_type_unknown())
                }
                b"array_creation_expression" => node.field(c"type").map_or_else(
                    || cbm_type_unknown(),
                    |element| self.array(self.parse(Some(element))),
                ),
                b"implicit_array_creation_expression" => {
                    self.array(cbm_type_unknown())
                }
                _ => cbm_type_unknown(),
            };
            if ty.is_null() { cbm_type_unknown() } else { ty }
        }
    }
}

/// C lends the file context and a node from its tree.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_cs_parse_type_node(
    ctx: *mut CSharpContext,
    node: &RawNode,
) -> Type {
    unsafe {
        let evaluator = Evaluator {
            ctx,
            view: cbm_cs_expression_view(ctx),
        };
        evaluator.parse((!node.is_null()).then(|| BorrowedNode::from_root(node)))
    }
}

/// C lends the file context and a node from its tree.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_cs_eval_expr_type(
    ctx: *mut CSharpContext,
    node: &RawNode,
) -> Type {
    unsafe {
        let evaluator = Evaluator {
            ctx,
            view: cbm_cs_expression_view(ctx),
        };
        evaluator.eval(
            (!node.is_null()).then(|| BorrowedNode::from_root(node)),
            evaluator.view.depth,
        )
    }
}
