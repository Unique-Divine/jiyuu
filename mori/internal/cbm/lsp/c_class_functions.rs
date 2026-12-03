//! C-family function scopes, class methods, and template refinement.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;
use std::slice;

use crate::c_member_lookup::{REFERENCE, first_return};
use crate::c_value_expr::{Context as Ast, named};
use crate::ffi_output::{c_str, write, written};
use crate::go_eval::native::{
    TYPE_NAMED, TYPE_PARAM, TYPE_POINTER, TYPE_TEMPLATE, Type, cbm_type_func,
    cbm_type_named,
};
use crate::native_scope::Scope;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, cbm_arena_alloc, cbm_arena_sprintf, cbm_arena_strdup,
    cbm_registry_lookup_method, cbm_registry_lookup_type,
};
use crate::php_trait_flatten::cbm_type_func_replace_returns;
use crate::rust_rustdoc::cbm_type_reference;

type Name = *const c_char;
type Node<'a> = BorrowedNode<'a>;
type Visit = unsafe extern "C" fn(*mut c_void, *const RawNode);
type Recover = unsafe extern "C" fn(*const RawNode) -> RawNode;

#[repr(C)]
struct Context {
    ast: Ast,
    class: *mut Name,
    function: *mut Name,
    namespace: Name,
    scope: *mut *mut Scope,
    in_template: bool,
    shared: bool,
    template_names: *mut *const Name,
    template_defaults: *mut *mut Type,
    num_params: *mut c_int,
    copy_owner: bool,
    owner_seen: *mut c_int,
    owner_failed: *mut bool,
    owner: unsafe extern "C" fn(*mut c_void, *const RawNode) -> Name,
    reserved: unsafe extern "C" fn(Name) -> bool,
    recover_name: Recover,
    recover_macro: Recover,
    recovered_scope: unsafe extern "C" fn(*const RawNode) -> bool,
    build_qn: unsafe extern "C" fn(*mut c_void, Name) -> Name,
    push_scope: unsafe extern "C" fn(*mut Arena, *mut Scope) -> *mut Scope,
    bind: unsafe extern "C" fn(*mut Scope, Name, Type),
    bind_parameter: Visit,
    walk: Visit,
    body_child: Visit,
    parse_decl: unsafe extern "C" fn(*mut c_void, *const RawNode) -> Type,
    children: unsafe extern "C" fn(
        *mut Arena,
        *const RawNode,
        *mut u32,
    ) -> *const RawNode,
    store_template_params: unsafe extern "C" fn(*mut c_void, Name, bool),
    store_min_params: unsafe extern "C" fn(*mut c_void, Name, c_int),
    refine_return:
        unsafe extern "C" fn(*mut c_void, *const RegisteredFunc, Type),
    register_method: unsafe extern "C" fn(*mut c_void, Name, Name, Name, Type),
}

unsafe extern "C" {
    fn cbm_c_append_class_method(
        ctx: *mut c_void,
        qualified: Name,
        receiver: Name,
        name: Name,
        signature: Type,
        min_params: c_int,
    );
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_store_template_param_names(
    arena: *mut Arena,
    slot: *mut *const Name,
    source: *const Name,
    count: c_int,
) {
    // SAFETY: C has selected the writable row and lends its slot and count names.
    unsafe {
        if slot.is_null() || !slot.read().is_null() {
            return;
        }
        let count = count as usize;
        let names = cbm_arena_alloc(arena, (count + 1) * size_of::<Name>())
            .cast::<Name>();
        if names.is_null() {
            return;
        }
        std::ptr::copy_nonoverlapping(source, names, count);
        names.add(count).write(null());
        written(names, count + 1);
        write(slot, names);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_store_min_params(
    slot: *mut c_int,
    min_params: c_int,
) {
    // SAFETY: C lends a writable row's arity slot when lookup succeeds.
    unsafe {
        if !slot.is_null() && slot.read() < 0 {
            write(slot, min_params);
        }
    }
}

unsafe fn method_returns(arena: *mut Arena, ret: Type) -> *const Type {
    // SAFETY: The arena owns the null-terminated array for the lifetime of the signature.
    unsafe {
        let returns =
            cbm_arena_alloc(arena, 2 * size_of::<Type>()).cast::<Type>();
        if !returns.is_null() {
            write(returns, ret);
            write(returns.add(1), null());
        }
        returns
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_register_class_method(
    ctx: *mut c_void,
    arena: *mut Arena,
    qualified: Name,
    receiver: Name,
    name: Name,
    ret: Type,
) {
    // SAFETY: C lends the resolver context, arena, names, and return type.
    unsafe {
        let returns = method_returns(arena, ret);
        if returns.is_null() {
            return;
        }
        let signature = cbm_type_func(arena.cast(), null(), null(), returns);
        cbm_c_append_class_method(ctx, qualified, receiver, name, signature, -1);
    }
}

/// C supplies the signature slot of the writable method layer. Both the
/// return list and the replacement signature must live in the resolver arena.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_refine_method_return(
    arena: *mut Arena,
    signature: *mut Type,
    ret: Type,
) {
    // SAFETY: The signature slot is writable for this call. The arena owns
    // the new array and the type constructor borrows it for the signature.
    unsafe {
        let returns = method_returns(arena, ret);
        if returns.is_null() {
            return;
        }
        let refined =
            cbm_type_func_replace_returns(arena.cast(), *signature, returns);
        write(signature, refined);
    }
}

impl Context {
    unsafe fn qualify(&self, prefix: Name, name: Name) -> Name {
        // SAFETY: C lends terminated strings and owns the formatted result.
        unsafe {
            cbm_arena_sprintf(self.ast.arena, c_str(c"%s.%s"), prefix, name)
        }
    }

    fn namespace_or_module(&self) -> Name {
        if self.namespace.is_null() {
            self.ast.module
        } else {
            self.namespace
        }
    }

    unsafe fn visit(&self, callback: Visit, node: Node<'_>) {
        // SAFETY: C borrows the current live node only during this call.
        unsafe {
            written(node.as_raw(), 1);
            callback(self.ast.native, node.as_raw());
        }
    }

    unsafe fn named_type(&self, name: Name) -> Type {
        // SAFETY: C owns the arena and lends a terminated name.
        unsafe { cbm_type_named(self.ast.arena.cast(), name) }
    }

    unsafe fn find_function<'tree>(
        &self,
        node: Node<'tree>,
    ) -> (Name, Option<Node<'tree>>) {
        // SAFETY: The declarator and its children belong to the source tree.
        unsafe {
            let mut decl = node.field(c"declarator");
            let mut name = null();
            let mut params = None;
            let mut macro_arg = RawNode::NULL;
            let mut recovered = false;
            for _ in 0..10 {
                let Some(node) = decl else { break };
                match node.kind().to_bytes() {
                    b"function_declarator" => {
                        decl = node.field(c"declarator");
                        params = node.field(c"parameters");
                        written(node.as_raw(), 1);
                        let real = (self.recover_name)(node.as_raw());
                        if !real.is_null() {
                            name = self.ast.text(BorrowedNode::from_root(&real));
                            break;
                        }
                        macro_arg = (self.recover_macro)(node.as_raw());
                        if !macro_arg.is_null() {
                            decl =
                                decl.and_then(|node| node.field(c"declarator"));
                        }
                    }
                    kind if matches!(
                        kind,
                        b"pointer_declarator" | b"reference_declarator"
                    ) || (recovered
                        && kind == b"pointer_type_declarator") =>
                    {
                        decl = node
                            .named_child_count()
                            .checked_sub(1)
                            .and_then(|last| node.named_child(last));
                    }
                    b"type_identifier" if recovered => {
                        name = self.ast.text(node);
                        break;
                    }
                    b"qualified_identifier" | b"scoped_identifier" => {
                        written(node.as_raw(), 1);
                        if (self.recovered_scope)(node.as_raw()) {
                            decl = node.field(c"name");
                            recovered = true;
                            continue;
                        }
                        name = self.ast.text(node);
                        if let Some(scope) = node.field(c"scope") {
                            let spelling = self.ast.text(scope);
                            if !spelling.is_null() {
                                let scope =
                                    (self.build_qn)(self.ast.native, spelling);
                                if !cbm_registry_lookup_type(
                                    self.ast.registry,
                                    scope,
                                )
                                .is_null()
                                {
                                    write(self.class, scope);
                                } else if !self.ast.module.is_null() {
                                    let scope =
                                        self.qualify(self.ast.module, scope);
                                    if !cbm_registry_lookup_type(
                                        self.ast.registry,
                                        scope,
                                    )
                                    .is_null()
                                    {
                                        write(self.class, scope);
                                    }
                                }
                            }
                        }
                        break;
                    }
                    b"identifier" | b"field_identifier" | b"destructor_name" => {
                        name = self.ast.text(node);
                        break;
                    }
                    _ => break,
                }
            }
            if !macro_arg.is_null() {
                let replacement =
                    self.ast.text(BorrowedNode::from_root(&macro_arg));
                if !name.is_null() && !replacement.is_null() && *replacement != 0
                {
                    name = if let Some(split) = CStr::from_ptr(name)
                        .to_bytes()
                        .windows(2)
                        .rposition(|pair| pair == b"::")
                    {
                        cbm_arena_sprintf(
                            self.ast.arena,
                            c_str(c"%.*s::%s"),
                            split as c_int,
                            name,
                            replacement,
                        )
                    } else {
                        replacement
                    };
                }
            }
            (name, params)
        }
    }

    unsafe fn function_name(&self, name: Name, saved_class: Name) -> Name {
        // SAFETY: C lends the resolver's scope names and type registry.
        unsafe {
            let qn = (self.build_qn)(self.ast.native, name);
            if qn.is_null() {
                return null();
            }
            let dot = libc::strrchr(qn, b'.'.into());
            let class = self.class.read();
            if !class.is_null() && class == saved_class && dot.is_null() {
                self.qualify(class, qn)
            } else if !class.is_null() && class != saved_class && !dot.is_null()
            {
                self.qualify(class, dot.add(1))
            } else if dot.is_null() && !self.namespace_or_module().is_null() {
                self.qualify(self.namespace_or_module(), qn)
            } else {
                qn
            }
        }
    }

    unsafe fn function(&self, node: Node<'_>) {
        // SAFETY: C lends the AST and mutable function, class, and scope slots.
        unsafe {
            let saved_class = self.class.read();
            let saved_function = self.function.read();
            let (name, params) = self.find_function(node);
            if name.is_null() || *name == 0 || (self.reserved)(name) {
                return;
            }
            written(node.as_raw(), 1);
            let mut qn = (self.owner)(self.ast.native, node.as_raw());
            if !qn.is_null() {
                write(self.owner_seen, self.owner_seen.read() + 1);
                if self.copy_owner {
                    qn = cbm_arena_strdup(self.ast.arena, qn);
                    if qn.is_null() {
                        write(self.owner_failed, true);
                        write(self.class, saved_class);
                        return;
                    }
                }
            } else {
                qn = self.function_name(name, saved_class);
            }
            write(self.function, qn);
            if self.in_template && self.num_params.read() > 0 && !self.shared {
                (self.store_template_params)(self.ast.native, qn, false);
            }
            let saved_scope = self.scope.read();
            let scope = (self.push_scope)(self.ast.arena, saved_scope);
            write(self.scope, scope);
            let class = self.class.read();
            if !class.is_null() {
                (self.bind)(
                    scope,
                    c_str(c"this"),
                    self.ast.pointer(self.named_type(class)),
                );
            }
            let mut total = 0;
            let mut defaults = 0;
            if let Some(params) = params {
                for param in named(params) {
                    if matches!(
                        param.kind().to_bytes(),
                        b"parameter_declaration"
                            | b"optional_parameter_declaration"
                    ) {
                        total += 1;
                        if param.field(c"default_value").is_some() {
                            defaults += 1;
                        }
                    }
                    self.visit(self.bind_parameter, param);
                }
            }
            if total > 0 && defaults > 0 {
                (self.store_min_params)(self.ast.native, qn, total - defaults);
            }
            if let Some(body) = node.field(c"body") {
                self.visit(self.walk, body);
            }
            write(self.scope, saved_scope);
            write(self.class, saved_class);
            write(self.function, saved_function);
        }
    }

    unsafe fn bind_derived_default(
        &self,
        class_node: Node<'_>,
        class_name: Name,
        class: Name,
    ) {
        // SAFETY: The class, defaults and names are live for the current template frame.
        unsafe {
            let Some(bases) = named(class_node)
                .find(|child| child.kind() == c"base_class_clause")
            else {
                return;
            };
            for base in
                named(bases).filter(|base| base.kind() != c"access_specifier")
            {
                let template = if base.kind() == c"template_type" {
                    Some(base)
                } else {
                    named(base).find(|child| child.kind() == c"template_type")
                };
                let Some(args) =
                    template.and_then(|node| node.field(c"arguments"))
                else {
                    continue;
                };
                for i in 0..args.named_child_count() {
                    let Some(arg) = args.named_child(i) else {
                        continue;
                    };
                    let arg = if arg.kind() == c"type_descriptor" {
                        arg.named_child(0).unwrap_or(arg)
                    } else {
                        arg
                    };
                    let name = self.ast.text(arg);
                    if name.is_null() || libc::strcmp(name, class_name) != 0 {
                        continue;
                    }
                    let names = self.template_names.read();
                    let defaults = self.template_defaults.read();
                    if !names.is_null()
                        && !defaults.is_null()
                        && (i as c_int) < self.num_params.read()
                        && !names.add(i as usize).read().is_null()
                        && defaults.add(i as usize).read().is_null()
                    {
                        write(defaults.add(i as usize), self.named_type(class));
                    }
                    break;
                }
            }
        }
    }

    unsafe fn register_method(&self, receiver: Name, name: Name, ret: Type) {
        // SAFETY: The receiver and name are live keys and C owns all affected rows.
        unsafe {
            let qn = self.qualify(receiver, name);
            let mut existing =
                cbm_registry_lookup_method(self.ast.registry, receiver, name);
            if existing.is_null() && !self.ast.module.is_null() {
                let len = libc::strlen(self.ast.module);
                if libc::strncmp(receiver, self.ast.module, len) == 0
                    && *receiver.add(len) as u8 == b'.'
                {
                    existing = cbm_registry_lookup_method(
                        self.ast.registry,
                        receiver.add(len + 1),
                        name,
                    );
                }
            }
            if !existing.is_null() {
                if let Some(old) = first_return(existing)
                    && (*old).kind == TYPE_NAMED
                    && !ret.is_null()
                    && matches!(
                        (*ret).kind,
                        TYPE_TEMPLATE | TYPE_PARAM | TYPE_POINTER | REFERENCE
                    )
                {
                    (self.refine_return)(self.ast.native, existing, ret);
                }
                return;
            }
            (self.register_method)(self.ast.native, qn, receiver, name, ret);
        }
    }

    unsafe fn predeclare(&self, receiver: Name, node: Node<'_>) {
        // SAFETY: The class child, declarators, and registry storage remain live.
        unsafe {
            if !matches!(
                node.kind().to_bytes(),
                b"field_declaration" | b"declaration" | b"function_definition"
            ) {
                return;
            }
            written(node.as_raw(), 1);
            let ret = (self.parse_decl)(self.ast.native, node.as_raw());
            for declarator in named(node) {
                let mut decl = Some(declarator);
                let mut actual = ret;
                for _ in 0..5 {
                    let Some(node) = decl else { break };
                    match node.kind().to_bytes() {
                        b"function_declarator" => {
                            if let Some(name) =
                                node.field(c"declarator").filter(|name| {
                                    matches!(
                                        name.kind().to_bytes(),
                                        b"field_identifier"
                                            | b"identifier"
                                            | b"destructor_name"
                                            | b"operator_name"
                                    )
                                })
                            {
                                let name = self.ast.text(name);
                                if !name.is_null() && *name != 0 {
                                    self.register_method(receiver, name, actual);
                                }
                            }
                            break;
                        }
                        b"reference_declarator" => {
                            actual = cbm_type_reference(
                                self.ast.arena.cast(),
                                actual,
                            );
                            decl = node.named_child(0);
                        }
                        b"pointer_declarator" => {
                            actual = self.ast.pointer(actual);
                            decl = node.named_child(0);
                        }
                        _ => break,
                    }
                }
            }
        }
    }

    unsafe fn class_children(&self, body: Node<'_>) -> &[RawNode] {
        // SAFETY: The native arena owns the array and retains it during the walk.
        unsafe {
            let mut count = 0;
            written(body.as_raw(), 1);
            let nodes =
                (self.children)(self.ast.arena, body.as_raw(), &mut count);
            if count == 0 {
                &[]
            } else {
                slice::from_raw_parts(nodes, count as usize)
            }
        }
    }

    unsafe fn class(&self, node: Node<'_>) {
        // SAFETY: The mutable class and template slots belong to the native context.
        unsafe {
            let previous = self.class.read();
            let names = self.template_names.read();
            let defaults = self.template_defaults.read();
            let count = self.num_params.read();
            if let Some(name) = node.field(c"name") {
                let name = self.ast.text(name);
                if !name.is_null() {
                    let prefix = self.namespace_or_module();
                    let qn = if prefix.is_null() {
                        name
                    } else {
                        self.qualify(prefix, name)
                    };
                    write(self.class, qn);
                    if self.in_template && !names.is_null() && count > 0 {
                        (self.store_template_params)(self.ast.native, qn, true);
                    }
                    if !qn.is_null() {
                        self.bind_derived_default(node, name, qn);
                    }
                }
            }
            if let Some(body) = node.field(c"body") {
                let class = self.class.read();
                if !class.is_null() {
                    for child in self.class_children(body) {
                        let child = BorrowedNode::from_root(child);
                        if child.is_named() {
                            self.predeclare(class, child);
                        }
                    }
                }
                for child in self.class_children(body) {
                    let child = BorrowedNode::from_root(child);
                    if child.is_named() {
                        self.visit(self.body_child, child);
                    }
                }
            }
            write(self.class, previous);
            write(self.template_names, names);
            write(self.template_defaults, defaults);
            write(self.num_params, count);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_process_class_or_function(
    ctx: &Context,
    node: RawNode,
    is_class: bool,
) {
    // SAFETY: C lends the node and current lexical scope for this walk.
    unsafe {
        let node = BorrowedNode::from_root(&node);
        if is_class {
            ctx.class(node)
        } else {
            ctx.function(node)
        }
    }
}
