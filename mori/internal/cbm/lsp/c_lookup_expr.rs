//! C-family expression types that depend on name, member, or call lookup.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::size_of_val;
use std::ptr::{self, null};

use crate::c_member_lookup::{
    FunctionRow, REFERENCE, RVALUE_REF, first_return, owner_type_params,
    template_arg, type_name,
};
use crate::c_value_expr::{Context as Ast, named};
use crate::ffi_output::{c_str, written};
use crate::go_eval::native::{
    TYPE_FUNC, TYPE_NAMED, TYPE_PARAM, TYPE_POINTER, TYPE_SLICE, TYPE_TEMPLATE,
    Template, Type, cbm_type_named, cbm_type_unknown,
};
use crate::java_access::cbm_type_is_unknown;
use crate::native_scope::{Scope, cbm_scope_lookup};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    RegisteredFunc, cbm_arena_alloc, cbm_arena_sprintf, cbm_arena_strndup,
    cbm_registry_lookup_func, cbm_registry_lookup_method,
    cbm_registry_lookup_type,
};
use crate::php_trait_flatten::cbm_type_func_replace_returns;
use crate::ts_member_lookup::cbm_type_substitute;
use crate::ts_relater::terminated;
use crate::ts_type_text::ffi::{cbm_type_template, cbm_type_type_param};

type Name = *const c_char;
type Names = *const Name;
type Node<'a> = BorrowedNode<'a>;
type Function = *const RegisteredFunc;
type ReadName = unsafe extern "C" fn(*mut c_void, Name) -> Name;
type ResolveType = unsafe extern "C" fn(*mut c_void, Name) -> Type;
type Lookup = unsafe extern "C" fn(*mut c_void, Name, Name) -> Function;

#[repr(C)]
struct Context {
    ast: Ast,
    scope: *const Scope,
    enclosing_class: Name,
    in_template: bool,
    resolve_name: ReadName,
    resolve_type: ResolveType,
    build_qn: ReadName,
    scope_class: ReadName,
    scope_member: Lookup,
    field_type: unsafe extern "C" fn(*mut c_void, Name, Name) -> Type,
    template_default: ResolveType,
}

unsafe extern "C" {
    fn c_simplify_type(ctx: *mut c_void, ty: Type, unwrap: bool) -> Type;
    fn c_lookup_member(
        ctx: *mut c_void,
        receiver: Name,
        method: Name,
    ) -> Function;
}

fn qualified(node: Node<'_>) -> bool {
    matches!(
        node.kind().to_bytes(),
        b"qualified_identifier" | b"scoped_identifier"
    )
}

unsafe fn signature(row: Function) -> Type {
    // SAFETY: A non-null row is borrowed from the registry.
    unsafe {
        row.cast::<FunctionRow>()
            .as_ref()
            .map_or(null(), |row| row.signature)
    }
}

unsafe fn strip_indirection(mut ty: Type) -> Type {
    // SAFETY: Each type tag identifies the active union member.
    unsafe {
        while let Some(value) = ty.as_ref() {
            if !matches!(value.kind, TYPE_POINTER | REFERENCE | RVALUE_REF) {
                break;
            }
            ty = value.data.element;
        }
        ty
    }
}

impl Context {
    unsafe fn module_name(&self, name: Name) -> Name {
        // SAFETY: The caller lends terminated names and a live arena.
        unsafe {
            cbm_arena_sprintf(
                self.ast.arena,
                c_str(c"%s.%s"),
                self.ast.module,
                name,
            )
        }
    }

    unsafe fn function(&self, name: Name) -> Function {
        // SAFETY: The registry owns the result and borrows the lookup key during lookup.
        unsafe { cbm_registry_lookup_func(self.ast.registry, name) }
    }

    unsafe fn resolved_function(&self, name: Name) -> Function {
        // SAFETY: The callback returns a terminated qualified name or NULL.
        unsafe {
            let qualified = (self.resolve_name)(self.ast.native, name);
            if qualified.is_null() {
                null()
            } else {
                self.function(qualified)
            }
        }
    }

    unsafe fn owner_params(&self, name: Name) -> Names {
        // SAFETY: The registry, arena, and name are borrowed from C.
        unsafe {
            owner_type_params(
                self.ast.arena,
                self.ast.registry,
                self.ast.module,
                name,
            )
        }
    }

    unsafe fn positional_substitute(
        &self,
        ty: Type,
        template: Template,
    ) -> Type {
        // SAFETY: Native substitution borrows the marked arrays synchronously.
        unsafe {
            let first = template_arg(template, 0);
            let second = template_arg(template, 1);
            let names = [
                c_str(c"T"),
                c_str(c"K"),
                c_str(c"V"),
                c_str(c"T1"),
                c_str(c"T2"),
                null(),
            ];
            let args = [first, first, second, first, second];
            written(names.as_ptr(), names.len());
            written(args.as_ptr(), args.len());
            cbm_type_substitute(
                self.ast.arena,
                ty,
                names.as_ptr(),
                args.as_ptr(),
            )
        }
    }

    unsafe fn copy_types(&self, types: &[Type]) -> *const Type {
        // SAFETY: The arena owns the allocated array. C can read the copied entries.
        unsafe {
            let out = cbm_arena_alloc(self.ast.arena, size_of_val(types))
                .cast::<Type>();
            if !out.is_null() {
                ptr::copy_nonoverlapping(types.as_ptr(), out, types.len());
                written(out, types.len());
            }
            out
        }
    }

    unsafe fn identifier(&self, node: Node<'_>) -> Type {
        // SAFETY: C lends the scope, tree, and name-resolution callbacks.
        unsafe {
            let name = self.ast.text(node);
            if name.is_null() {
                return cbm_type_unknown();
            }
            let scoped = cbm_scope_lookup(self.scope, name);
            if !cbm_type_is_unknown(scoped) {
                return scoped;
            }
            let function = signature(self.resolved_function(name));
            if !function.is_null() {
                return function;
            }
            let ty = (self.resolve_type)(self.ast.native, name);
            if !ty.is_null() && (*ty).kind == TYPE_NAMED {
                ty
            } else {
                cbm_type_unknown()
            }
        }
    }

    unsafe fn field(&self, node: Node<'_>) -> Type {
        // SAFETY: C lends the tree, receiver type, and registry throughout the lookup.
        unsafe {
            let (Some(argument), Some(field)) =
                (node.field(c"argument"), node.field(c"field"))
            else {
                return cbm_type_unknown();
            };
            let name = self.ast.text(field);
            if name.is_null() {
                return cbm_type_unknown();
            }
            let object = self.ast.eval(Some(argument));
            if cbm_type_is_unknown(object) {
                return cbm_type_unknown();
            }
            let arrow = node
                .indexed_children()
                .filter(|child| !child.is_named())
                .any(|child| {
                    let token = self.ast.text(child);
                    !token.is_null() && libc::strcmp(token, c_str(c"->")) == 0
                });
            let base = c_simplify_type(self.ast.native, object, arrow);
            let receiver = type_name(base);
            if receiver.is_null() {
                return cbm_type_unknown();
            }
            let method =
                signature(c_lookup_member(self.ast.native, receiver, name));
            if !method.is_null() {
                return method;
            }
            let mut ty = (self.field_type)(self.ast.native, receiver, name);
            if ty.is_null() || cbm_type_is_unknown(ty) {
                return cbm_type_unknown();
            }
            if (*base).kind != TYPE_TEMPLATE {
                return ty;
            }
            let template = (*base).data.template;
            let mut is_param = (*ty).kind == TYPE_PARAM;
            if (*ty).kind == TYPE_NAMED {
                let params = self.owner_params(receiver);
                if !params.is_null() {
                    let qualified = (*ty).data.name;
                    let dot = libc::strrchr(qualified, b'.'.into());
                    let short =
                        if dot.is_null() { qualified } else { dot.add(1) };
                    if terminated(params)
                        .any(|param| libc::strcmp(param, short) == 0)
                    {
                        ty = cbm_type_type_param(self.ast.arena.cast(), short);
                        is_param = true;
                    }
                }
            }
            if is_param && !template.args.is_null() {
                let params = self.owner_params(receiver);
                return if params.is_null() {
                    self.positional_substitute(ty, template)
                } else {
                    cbm_type_substitute(
                        self.ast.arena,
                        ty,
                        params,
                        template.args,
                    )
                };
            }
            ty
        }
    }

    unsafe fn explicit_return(
        &self,
        row: Function,
        arguments: Option<Node<'_>>,
        wrap_named: bool,
    ) -> Type {
        // SAFETY: The function and arguments borrow the live registry and tree.
        unsafe {
            let row_signature = signature(row);
            let Some(mut ret) = first_return(row) else {
                return row_signature;
            };
            let mut types = [null(); 16];
            let mut count = 0;
            if let Some(arguments) = arguments {
                for argument in named(arguments)
                    .filter_map(|arg| {
                        if arg.kind() == c"type_descriptor" {
                            arg.named_child(0)
                        } else {
                            Some(arg)
                        }
                    })
                    .take(15)
                {
                    types[count] = self.ast.parse(Some(argument));
                    count += 1;
                }
            }
            if count > 0 {
                let params = (*row.cast::<FunctionRow>()).type_params;
                let fallback =
                    [c_str(c"T"), c_str(c"U"), c_str(c"V"), c_str(c"W"), null()];
                let params = if params.is_null() {
                    written(fallback.as_ptr(), fallback.len());
                    fallback.as_ptr()
                } else {
                    params
                };
                written(types.as_ptr(), types.len());
                ret = cbm_type_substitute(
                    self.ast.arena,
                    ret,
                    params,
                    types.as_ptr(),
                );
                if wrap_named && (*ret).kind == TYPE_NAMED {
                    let args = self.copy_types(&types[..=count]);
                    ret = cbm_type_template(
                        self.ast.arena.cast(),
                        (*ret).data.name,
                        args,
                        count as c_int,
                    );
                }
            }
            let returns = self.copy_types(&[ret, null()]);
            cbm_type_func_replace_returns(
                self.ast.arena.cast(),
                row_signature,
                returns,
            )
        }
    }

    unsafe fn qualified_value(&self, node: Node<'_>) -> Type {
        // SAFETY: The tree and all registry and scope keys are borrowed from C.
        unsafe {
            let mut spelling = self.ast.text(node);
            if spelling.is_null() {
                return cbm_type_unknown();
            }
            let mut explicit = None;
            if let Some(template) = node
                .field(c"name")
                .filter(|name| name.kind() == c"template_function")
            {
                explicit = template.field(c"arguments");
                let scope = node
                    .field(c"scope")
                    .map_or(null(), |scope| self.ast.text(scope));
                let name = template
                    .field(c"name")
                    .map_or(null(), |name| self.ast.text(name));
                if !name.is_null() {
                    spelling = if scope.is_null() {
                        name
                    } else {
                        cbm_arena_sprintf(
                            self.ast.arena,
                            c_str(c"%s::%s"),
                            scope,
                            name,
                        )
                    };
                }
            }
            let qn = (self.build_qn)(self.ast.native, spelling);
            let mut row = if self.ast.module.is_null() {
                null()
            } else {
                self.function(self.module_name(qn))
            };
            if row.is_null() {
                row = self.function(qn);
            }
            let mut dot = null();
            if row.is_null() && !qn.is_null() && !self.ast.module.is_null() {
                dot = libc::strrchr(qn, b'.'.into());
                if !dot.is_null() {
                    let bare = dot.add(1);
                    row = self.function(self.module_name(bare));
                    if row.is_null() {
                        row = self.function(bare);
                    }
                }
            }
            let function = signature(row);
            if !function.is_null() {
                return if explicit.is_some() {
                    self.explicit_return(row, explicit, true)
                } else {
                    function
                };
            }

            if !cbm_registry_lookup_type(self.ast.registry, qn).is_null() {
                return cbm_type_named(self.ast.arena.cast(), qn);
            }
            if !self.ast.module.is_null() {
                let name = self.module_name(qn);
                if !cbm_registry_lookup_type(self.ast.registry, name).is_null() {
                    return cbm_type_named(self.ast.arena.cast(), name);
                }
            }
            if dot.is_null() && !qn.is_null() {
                dot = libc::strrchr(qn, b'.'.into());
            }
            if dot.is_null() {
                return cbm_type_unknown();
            }
            let prefix_len = dot.offset_from(qn) as usize;
            let enumeration = cbm_arena_strndup(self.ast.arena, qn, prefix_len);
            if !enumeration.is_null() {
                if !cbm_registry_lookup_type(self.ast.registry, enumeration)
                    .is_null()
                {
                    return cbm_type_named(self.ast.arena.cast(), enumeration);
                }
                if !self.ast.module.is_null() {
                    let name = self.module_name(enumeration);
                    if !cbm_registry_lookup_type(self.ast.registry, name)
                        .is_null()
                    {
                        return cbm_type_named(self.ast.arena.cast(), name);
                    }
                }
            }
            let member = dot.add(1);
            if self.in_template {
                let name = cbm_arena_strndup(self.ast.arena, qn, prefix_len);
                if !name.is_null() {
                    let default = (self.template_default)(self.ast.native, name);
                    if !default.is_null() {
                        let receiver = type_name(c_simplify_type(
                            self.ast.native,
                            default,
                            false,
                        ));
                        if !receiver.is_null() {
                            let method = signature(cbm_registry_lookup_method(
                                self.ast.registry,
                                receiver,
                                member,
                            ));
                            if !method.is_null() {
                                return method;
                            }
                            let name = cbm_arena_sprintf(
                                self.ast.arena,
                                c_str(c"%s.%s"),
                                receiver,
                                member,
                            );
                            let function = signature(self.function(name));
                            if !function.is_null() {
                                return function;
                            }
                        }
                    }
                }
            }
            let name = cbm_arena_strndup(self.ast.arena, qn, prefix_len);
            let owner = (self.scope_class)(self.ast.native, name);
            if !owner.is_null() {
                let method = signature((self.scope_member)(
                    self.ast.native,
                    owner,
                    member,
                ));
                if !method.is_null() {
                    return method;
                }
            }
            cbm_type_unknown()
        }
    }

    unsafe fn template_function(&self, name_node: Node<'_>) -> Function {
        // SAFETY: The node borrows the live tree and its name is copied into the arena.
        unsafe {
            let name = self.ast.text(name_node);
            if name.is_null() {
                return null();
            }
            if !qualified(name_node) {
                return self.resolved_function(name);
            }
            let qn = (self.build_qn)(self.ast.native, name);
            let row = self.function(qn);
            if row.is_null() && !self.ast.module.is_null() {
                self.function(self.module_name(qn))
            } else {
                row
            }
        }
    }

    unsafe fn receiver_substitution(
        &self,
        function: Node<'_>,
        ret: Type,
    ) -> Option<Type> {
        // SAFETY: The receiver, field text, registry parameters and type arrays remain live.
        unsafe {
            let object = self.ast.eval(Some(function.field(c"argument")?));
            let object =
                c_simplify_type(self.ast.native, object, false).as_ref()?;
            if object.kind != TYPE_TEMPLATE {
                return None;
            }
            let template = object.data.template;
            if template.args.is_null() {
                return None;
            }
            let method_name = function
                .field(c"field")
                .map_or(null(), |field| self.ast.text(field));
            let mut params = null();
            if !template.name.is_null() && !method_name.is_null() {
                let method =
                    c_lookup_member(self.ast.native, template.name, method_name);
                if let Some(method) = method.cast::<FunctionRow>().as_ref() {
                    params = method.type_params;
                }
            }
            if params.is_null() && !template.name.is_null() {
                params = self.owner_params(template.name);
            }
            Some(if params.is_null() {
                self.positional_substitute(ret, template)
            } else {
                cbm_type_substitute(self.ast.arena, ret, params, template.args)
            })
        }
    }

    unsafe fn deduced_return(
        &self,
        function: Node<'_>,
        call: Node<'_>,
        ret: Type,
    ) -> Type {
        // SAFETY: C lends signature and type parameter vectors and the live call tree.
        unsafe {
            let row = match function.kind().to_bytes() {
                b"identifier" => {
                    let name = self.ast.text(function);
                    if name.is_null() {
                        null()
                    } else {
                        self.resolved_function(name)
                    }
                }
                b"qualified_identifier" | b"scoped_identifier" => {
                    let name = self.ast.text(function);
                    if name.is_null() {
                        null()
                    } else {
                        self.function((self.build_qn)(self.ast.native, name))
                    }
                }
                b"template_function" => function
                    .field(c"name")
                    .map_or(null(), |name| self.template_function(name)),
                _ => null(),
            };
            let Some(row) = row.cast::<FunctionRow>().as_ref() else {
                return ret;
            };
            let Some(sig) = row.signature.as_ref() else {
                return ret;
            };
            if sig.kind != TYPE_FUNC || row.type_params.is_null() {
                return ret;
            }
            let mut names = [null(); 8];
            let mut count = 0;
            for name in terminated(row.type_params) {
                if count == names.len() {
                    return ret;
                }
                names[count] = name;
                count += 1;
            }
            if count == 0 {
                return ret;
            }
            let mut deduced: [Type; 8] = [null(); 8];
            if let Some(args) = call.field(c"arguments") {
                let formals = terminated(sig.data.signature.params);
                for (formal, arg) in formals.zip(named(args)) {
                    let actual = self.ast.eval(Some(arg));
                    if cbm_type_is_unknown(actual) {
                        continue;
                    }
                    let formal = strip_indirection(formal);
                    if !formal.is_null() && (*formal).kind == TYPE_PARAM {
                        let name = (*formal).data.name;
                        if let Some(i) = names[..count]
                            .iter()
                            .position(|&param| libc::strcmp(param, name) == 0)
                            && deduced[i].is_null()
                        {
                            deduced[i] = strip_indirection(actual);
                        }
                    }
                }
            }
            if deduced.iter().any(|ty| !ty.is_null()) {
                written(deduced.as_ptr(), deduced.len());
                let replaced = cbm_type_substitute(
                    self.ast.arena,
                    ret,
                    row.type_params,
                    deduced.as_ptr(),
                );
                if !replaced.is_null() {
                    return replaced;
                }
            }
            ret
        }
    }

    unsafe fn call(&self, node: Node<'_>) -> Type {
        // SAFETY: The tree, symbol rows, and types are borrowed from C.
        unsafe {
            let Some(function) = node.field(c"function") else {
                return cbm_type_unknown();
            };
            let spelling = match function.kind().to_bytes() {
                b"identifier"
                | b"qualified_identifier"
                | b"scoped_identifier" => self.ast.text(function),
                b"template_function" => function
                    .field(c"name")
                    .map_or(null(), |name| self.ast.text(name)),
                _ => null(),
            };
            if !spelling.is_null()
                && matches!(
                    CStr::from_ptr(spelling).to_bytes(),
                    b"std::move" | b"move" | b"std::forward" | b"forward"
                )
                && let Some(arg) = node
                    .field(c"arguments")
                    .and_then(|args| args.named_child(0))
            {
                let argument = c_simplify_type(
                    self.ast.native,
                    self.ast.eval(Some(arg)),
                    false,
                );
                if !cbm_type_is_unknown(argument) {
                    return argument;
                }
            }
            let ty = self.ast.eval(Some(function));
            let Some(function_type) = ty.as_ref() else {
                return cbm_type_unknown();
            };
            if function_type.kind == TYPE_FUNC
                && let Some(&returns) =
                    function_type.data.signature.returns.as_ref()
                && !returns.is_null()
            {
                let mut ret = returns;
                if matches!(
                    (*ret).kind,
                    TYPE_PARAM
                        | TYPE_NAMED
                        | TYPE_POINTER
                        | REFERENCE
                        | RVALUE_REF
                        | TYPE_TEMPLATE
                        | TYPE_SLICE
                ) {
                    let substituted = if function.kind() == c"field_expression" {
                        self.receiver_substitution(function, ret)
                    } else {
                        None
                    };
                    ret = substituted.unwrap_or_else(|| {
                        self.deduced_return(function, node, ret)
                    });
                }
                let Some(value) = ret.as_ref() else {
                    return cbm_type_unknown();
                };
                return if matches!(value.kind, REFERENCE | RVALUE_REF) {
                    value.data.element
                } else {
                    ret
                };
            }
            if function_type.kind == TYPE_NAMED {
                ty
            } else {
                cbm_type_unknown()
            }
        }
    }
}

/// NULL marks expression kinds handled by the value evaluator.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_eval_lookup_expr(
    ctx: &Context,
    node: RawNode,
    kind: Name,
) -> Type {
    // SAFETY: C lends the resolver and a live Tree-sitter node and kind.
    unsafe {
        let node = BorrowedNode::from_root(&node);
        match CStr::from_ptr(kind).to_bytes() {
            b"identifier" => ctx.identifier(node),
            b"this" => {
                if ctx.enclosing_class.is_null() {
                    cbm_type_unknown()
                } else {
                    ctx.ast.pointer(cbm_type_named(
                        ctx.ast.arena.cast(),
                        ctx.enclosing_class,
                    ))
                }
            }
            b"field_expression" => ctx.field(node),
            b"qualified_identifier" | b"scoped_identifier" => {
                ctx.qualified_value(node)
            }
            b"template_function" => {
                let Some(name) = node.field(c"name") else {
                    return cbm_type_unknown();
                };
                let function = ctx.template_function(name);
                if signature(function).is_null() {
                    cbm_type_unknown()
                } else {
                    ctx.explicit_return(
                        function,
                        node.field(c"arguments"),
                        false,
                    )
                }
            }
            b"call_expression" => ctx.call(node),
            _ => null(),
        }
    }
}
