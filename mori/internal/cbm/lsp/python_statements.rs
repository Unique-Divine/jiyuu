//! Apply Python statement bindings in source order.

use std::ffi::{CStr, c_void};
use std::ptr;

use crate::go_eval::native::Type;
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_alloc};
use crate::python_expression::{
    Context, Expression, Kind, Name, Native as ExpressionNative, unknown,
};

#[repr(C)]
#[derive(Clone, Copy)]
struct Callable {
    target: Name,
    lexical_alias: bool,
}

#[repr(C)]
struct Native {
    callable: unsafe extern "C" fn(Context, *const RawNode) -> Callable,
    reference: unsafe extern "C" fn(Context, Name, Name, *const RawNode, Name),
    bind: unsafe extern "C" fn(Context, Name, Type, Name),
    lambda: unsafe extern "C" fn(Context, Name, *const RawNode),
    dictionary: unsafe extern "C" fn(Context, Name, *const RawNode),
    register_field: unsafe extern "C" fn(Context, Name, Name, Type),
    invalidate: unsafe extern "C" fn(Context, *const RawNode),
    walk: unsafe extern "C" fn(Context, *const RawNode),
    push_scope: unsafe extern "C" fn(Context) -> *mut c_void,
    restore_scope: unsafe extern "C" fn(Context, *mut c_void),
    lookup: unsafe extern "C" fn(Context, Name) -> Type,
}

struct Statement<'a> {
    expression: Expression<'a>,
    context: Context,
    native: &'a Native,
    class_body: bool,
    class: Name,
}

impl Statement<'_> {
    fn bind(&self, name: Name, ty: Type, callable: Name) {
        // SAFETY: The host owns the scope and all borrowed names and types.
        unsafe { (self.native.bind)(self.context, name, ty, callable) };
    }

    fn assignment(&self, node: Node<'_>) {
        let right = node.field(c"right");
        let mut ty = self.expression.eval(right);
        let mut callable = ptr::null();
        if let Some(right) = right {
            // SAFETY: The callback borrows the live RHS and file context.
            let proof =
                unsafe { (self.native.callable)(self.context, right.as_raw()) };
            callable = proof.target;
            if !callable.is_null() && right.kind() == c"identifier" {
                let spelling = self.expression.text(right);
                let strategy = if proof.lexical_alias {
                    c"lsp_callable_alias"
                } else {
                    c"lsp_callable_value_reference"
                };
                // SAFETY: The proof and spelling live in the file arena.
                unsafe {
                    (self.native.reference)(
                        self.context,
                        callable,
                        spelling,
                        right.as_raw(),
                        strategy.as_ptr(),
                    );
                }
            }
        }
        if let Some(annotation) = node.field(c"type") {
            let text = self.expression.text(annotation);
            // SAFETY: A non-null spelling is an arena-owned C string.
            if !text.is_null() && unsafe { *text } != 0 {
                ty = self.expression.annotation(text);
            }
        }
        let Some(left) = node.field(c"left") else {
            return;
        };
        match left.kind().to_bytes() {
            b"pattern_list" | b"tuple_pattern" | b"list_pattern"
            | b"expression_list" => self.unpack_assignment(left, ty),
            b"identifier" => {
                let name = self.expression.text(left);
                if name.is_null() {
                    return;
                }
                self.bind(name, ty, callable);
                if self.class_body {
                    return;
                }
                if let Some(right) = right {
                    // SAFETY: The C dispatch map retains the node and name
                    // only for their owning file.
                    unsafe {
                        match right.kind().to_bytes() {
                            b"lambda" => {
                                (self.native.lambda)(
                                    self.context,
                                    name,
                                    right.as_raw(),
                                );
                            }
                            b"dictionary" => {
                                (self.native.dictionary)(
                                    self.context,
                                    name,
                                    right.as_raw(),
                                );
                            }
                            _ => {}
                        }
                    }
                }
            }
            b"attribute" => self.assign_field(left, ty),
            _ => {}
        }
    }

    fn assign_field(&self, left: Node<'_>, ty: Type) {
        let (Some(object), Some(attr)) =
            (left.field(c"object"), left.field(c"attribute"))
        else {
            return;
        };
        if object.kind() != c"identifier" || self.class.is_null() {
            return;
        }
        let receiver = self.expression.text(object);
        let name = self.expression.text(attr);
        // SAFETY: Both names are file-arena C strings if present.
        if !receiver.is_null()
            && !name.is_null()
            && matches!(
                unsafe { CStr::from_ptr(receiver) }.to_bytes(),
                b"self" | b"cls"
            )
        {
            unsafe {
                (self.native.register_field)(self.context, self.class, name, ty)
            };
        }
    }

    fn unpack_assignment(&self, left: Node<'_>, ty: Type) {
        let view = self.expression.view(ty);
        let tuple = view.tuple_children();
        let element = self.expression.element(ty);
        for (i, target) in left.named_children().enumerate() {
            let rest = matches!(
                target.kind().to_bytes(),
                b"list_splat_pattern" | b"list_splat"
            );
            let target = if rest {
                target.named_children().next().unwrap_or(target)
            } else {
                target
            };
            if target.kind() != c"identifier" {
                continue;
            }
            let name = self.expression.text(target);
            if name.is_null() {
                continue;
            }
            let binding = if rest {
                if element.is_null() {
                    unknown()
                } else {
                    self.expression.template(c"list", &[element])
                }
            } else {
                tuple
                    .get(i)
                    .copied()
                    .filter(|ty| !ty.is_null())
                    .unwrap_or_else(|| {
                        if element.is_null() {
                            unknown()
                        } else {
                            element
                        }
                    })
            };
            self.bind(name, binding, ptr::null());
        }
    }

    fn bind_for_target(&self, target: Node<'_>, ty: Type) {
        match target.kind().to_bytes() {
            b"identifier" => {
                let name = self.expression.text(target);
                if !name.is_null() {
                    self.bind(name, ty, ptr::null());
                }
            }
            b"pattern_list" | b"tuple_pattern" | b"list_pattern" => {
                let view = self.expression.view(ty);
                let tuple = view.tuple_children();
                for (i, child) in target.named_children().enumerate() {
                    if child.kind() != c"identifier" {
                        continue;
                    }
                    let name = self.expression.text(child);
                    if !name.is_null() {
                        let member =
                            tuple.get(i).copied().filter(|ty| !ty.is_null());
                        self.bind(
                            name,
                            member.unwrap_or_else(unknown),
                            ptr::null(),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    fn for_statement(&self, node: Node<'_>) {
        let left = node.field(c"left");
        let mut element = unknown();
        if let Some(right) = node.field(c"right") {
            let iterable = self.expression.eval(Some(right));
            element = self.expression.element(iterable);
            let view = self.expression.view(iterable);
            if self.expression.view(element).kind == Kind::UNKNOWN
                && view.kind == Kind::NAMED
                && let Some(method) =
                    self.expression.method(view.name, c"__anext__".as_ptr())
            {
                let ret = self.expression.returns(method, view.name);
                if self.expression.view(ret).kind != Kind::UNKNOWN {
                    element = ret;
                }
            }
        }
        if let Some(left) = left {
            self.bind_for_target(left, element);
        }
    }

    fn with_item(&self, item: Node<'_>) {
        let mut value = item.field(c"value");
        let mut alias = item.field(c"alias");
        if (value.is_none() || alias.is_none())
            && let Some(pattern) = item
                .named_children()
                .find(|child| child.kind() == c"as_pattern")
        {
            let mut children = pattern.named_children();
            value = children.next().or(value);
            alias = children
                .next()
                .or(alias)
                .or_else(|| pattern.field(c"alias"));
        }
        let Some(alias) = alias.and_then(identifier_target) else {
            return;
        };
        let name = self.expression.text(alias);
        if name.is_null() {
            return;
        }
        let mut ty = self.expression.eval(value);
        let view = self.expression.view(ty);
        if view.kind == Kind::NAMED {
            let enter = self
                .expression
                .method(view.name, c"__aenter__".as_ptr())
                .or_else(|| {
                    self.expression.method(view.name, c"__enter__".as_ptr())
                });
            if let Some(enter) = enter {
                let ret = self.expression.returns(enter, view.name);
                if self.expression.view(ret).kind != Kind::UNKNOWN {
                    ty = ret;
                }
            }
        }
        self.bind(name, ty, ptr::null());
    }

    fn except(&self, clause: Node<'_>) {
        let mut ty = None;
        let mut alias = None;
        for child in clause.named_children() {
            match child.kind().to_bytes() {
                b"block" => {}
                b"as_pattern" => {
                    let mut children = child.named_children();
                    ty = children.next().or(ty);
                    alias = children.next().or(alias);
                    if let Some(node) = alias
                        && node.kind() == c"as_pattern_target"
                    {
                        alias = node.named_children().next().or(alias);
                    }
                }
                _ if ty.is_none() => ty = Some(child),
                b"identifier" if alias.is_none() => alias = Some(child),
                _ => {}
            }
        }
        if let (Some(ty), Some(alias)) = (ty, alias)
            && alias.kind() == c"identifier"
        {
            let name = self.expression.text(alias);
            let annotation = self.expression.text(ty);
            if !name.is_null() && !annotation.is_null() {
                self.bind(
                    name,
                    self.expression.annotation(annotation),
                    ptr::null(),
                );
            }
        }
    }

    fn process(&self, node: Node<'_>) {
        match node.kind().to_bytes() {
            b"assignment" => self.assignment(node),
            b"for_statement" => self.for_statement(node),
            b"with_statement" => {
                for clause in node
                    .named_children()
                    .filter(|child| child.kind() == c"with_clause")
                {
                    for item in clause
                        .named_children()
                        .filter(|child| child.kind() == c"with_item")
                    {
                        self.with_item(item);
                    }
                }
            }
            b"try_statement" => {
                for clause in node
                    .named_children()
                    .filter(|child| child.kind() == c"except_clause")
                {
                    self.except(clause);
                }
            }
            _ => {}
        }
    }

    fn isinstance(&self, node: Node<'_>) -> Option<(Name, Type)> {
        if node.kind() != c"call" {
            return None;
        }
        let function = node.field(c"function")?;
        if function.kind() != c"identifier" {
            return None;
        }
        let name = self.expression.text(function);
        if !text_is(name, c"isinstance") {
            return None;
        }
        let mut args = node.field(c"arguments")?.named_children();
        let variable = args.next()?;
        let annotation = args.next()?;
        if variable.kind() != c"identifier" {
            return None;
        }
        let name = self.expression.text(variable);
        if name.is_null() {
            return None;
        }
        let annotation = self.expression.text(annotation);
        if annotation.is_null() {
            return None;
        }
        Some((name, self.expression.annotation(annotation)))
    }

    fn compare_none(&self, node: Node<'_>) -> Option<(Name, bool)> {
        if node.kind() != c"comparison_operator" {
            return None;
        }
        let mut left = None;
        let mut right = None;
        let mut comparison = false;
        let mut negated = false;
        for child in node.indexed_children() {
            if child.is_named() {
                if left.is_none() {
                    left = Some(child);
                } else {
                    right = Some(child);
                }
                continue;
            }
            let token = self.expression.text(child);
            if text_is(token, c"is") {
                comparison = true;
            } else if text_is(token, c"is not") {
                comparison = true;
                negated = true;
            }
        }
        if !comparison {
            return None;
        }
        let (left, right) = (left?, right?);
        let left_text = self.expression.text(left);
        let right_text = self.expression.text(right);
        if left_text.is_null() || right_text.is_null() {
            return None;
        }
        let variable = if text_is(right_text, c"None") {
            underlying_identifier(left)?
        } else if text_is(left_text, c"None") {
            underlying_identifier(right)?
        } else {
            return None;
        };
        let name = self.expression.text(variable);
        (!name.is_null()).then_some((name, negated))
    }

    fn strip_none(&self, ty: Type) -> Type {
        let view = self.expression.view(ty);
        if view.kind != Kind::UNION {
            return ty;
        }
        let members = view.children();
        // SAFETY: The host provides a live file arena and aligned pointer storage.
        let kept = unsafe {
            cbm_arena_alloc(
                self.expression.arena,
                (members.len() + 1) * size_of::<Type>(),
            )
            .cast::<Type>()
        };
        if kept.is_null() {
            return ty;
        }
        let mut count = 0;
        for &member in members {
            let view = self.expression.view(member);
            if view.kind == Kind::BUILTIN && view.name() == Some(c"None") {
                continue;
            }
            // SAFETY: Each retained member has one slot in the array.
            unsafe { kept.add(count).write(member) };
            count += 1;
        }
        match count {
            0 => unknown(),
            // SAFETY: The preceding loop initialized exactly count entries.
            1 => unsafe { kept.read() },
            _ => self.expression.make(Kind::UNION, ptr::null(), unsafe {
                std::slice::from_raw_parts(kept, count)
            }),
        }
    }

    fn bind_non_none(&self, name: Name) {
        // SAFETY: The host scope and name remain live during lookup.
        let current = unsafe { (self.native.lookup)(self.context, name) };
        if self.expression.view(current).kind != Kind::UNKNOWN {
            self.bind(name, self.strip_none(current), ptr::null());
        }
    }

    fn walrus(&self, node: Node<'_>) {
        if matches!(
            node.kind().to_bytes(),
            b"named_expression" | b"assignment_expression"
        ) && let Some(left) =
            node.field(c"name").or_else(|| node.field(c"left"))
            && let Some(right) =
                node.field(c"value").or_else(|| node.field(c"right"))
            && left.kind() == c"identifier"
        {
            let name = self.expression.text(left);
            if !name.is_null() {
                self.bind(name, self.expression.eval(Some(right)), ptr::null());
            }
        }
        for child in node.named_children() {
            self.walrus(child);
        }
    }

    fn walk_if(&self, node: Node<'_>) {
        let condition = node.field(c"condition");
        let consequence = node.field(c"consequence");
        let alternative = node.field(c"alternative");

        // SAFETY: All nodes and the mutable scope belong to the live file.
        unsafe {
            for block in [consequence, alternative].into_iter().flatten() {
                (self.native.invalidate)(self.context, block.as_raw());
            }
            if let Some(condition) = condition {
                self.walrus(condition);
                (self.native.walk)(self.context, condition.as_raw());
            }
        }
        let negated_instance = condition
            .filter(|node| node.kind() == c"not_operator")
            .and_then(|node| node.named_children().next())
            .and_then(|inner| self.isinstance(inner));
        let early_non_none = condition
            .and_then(|node| self.compare_none(node))
            .filter(|(_, negated)| !negated);

        if let Some(body) = consequence {
            // SAFETY: C opens a child scope and lends its previous scope handle.
            let saved = unsafe { (self.native.push_scope)(self.context) };
            if let Some((name, ty)) =
                condition.and_then(|cond| self.isinstance(cond))
                && !ty.is_null()
            {
                self.bind(name, ty, ptr::null());
            }
            if let Some((name, true)) =
                condition.and_then(|cond| self.compare_none(cond))
            {
                self.bind_non_none(name);
            }
            // SAFETY: The body and saved scope belong to the live file.
            unsafe {
                (self.native.walk)(self.context, body.as_raw());
                (self.native.restore_scope)(self.context, saved);
            }
        }
        if let Some(alternative) = alternative {
            // SAFETY: The alternative belongs to the same live file.
            unsafe { (self.native.walk)(self.context, alternative.as_raw()) };
        }
        if consequence.is_some_and(block_terminates) {
            if let Some((name, ty)) = negated_instance
                && !ty.is_null()
            {
                self.bind(name, ty, ptr::null());
            }
            if let Some((name, _)) = early_non_none {
                self.bind_non_none(name);
            }
        }
    }
}

fn identifier_target(node: Node<'_>) -> Option<Node<'_>> {
    if node.kind() == c"identifier" {
        Some(node)
    } else {
        node.named_children()
            .next()
            .filter(|child| child.kind() == c"identifier")
    }
}

fn underlying_identifier(mut node: Node<'_>) -> Option<Node<'_>> {
    loop {
        match node.kind().to_bytes() {
            b"identifier" => return Some(node),
            b"parenthesized_expression" => {
                node = node.named_children().next()?
            }
            b"named_expression" | b"assignment_expression" => {
                return node
                    .field(c"name")
                    .or_else(|| node.field(c"left"))
                    .filter(|node| node.kind() == c"identifier");
            }
            _ => return None,
        }
    }
}

fn block_terminates(block: Node<'_>) -> bool {
    block.named_children().last().is_some_and(|last| {
        matches!(
            last.kind().to_bytes(),
            b"return_statement"
                | b"raise_statement"
                | b"break_statement"
                | b"continue_statement"
        )
    })
}

fn text_is(name: Name, expected: &CStr) -> bool {
    // SAFETY: The private callers lend arena text for the current statement.
    !name.is_null() && unsafe { CStr::from_ptr(name) } == expected
}

/// # Safety
/// C supplies a live file, node and tree, and both callback tables.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_process_statement(
    context: Context,
    arena: *mut Arena,
    expression: *const ExpressionNative,
    native: *const Native,
    node: *const RawNode,
    class_body: bool,
    class: Name,
) {
    // SAFETY: The caller owns the file, tree, and callback tables.
    unsafe {
        Statement {
            expression: Expression::new(context, arena, &*expression),
            context,
            native: &*native,
            class_body,
            class,
        }
        .process(Node::from_root(&*node));
    }
}

/// # Safety
/// C supplies a live file, target node and tree, and both callback tables.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_bind_for_target(
    context: Context,
    arena: *mut Arena,
    expression: *const ExpressionNative,
    native: *const Native,
    target: *const RawNode,
    ty: Type,
) {
    // SAFETY: The caller owns the file, tree, and callback tables.
    unsafe {
        Statement {
            expression: Expression::new(context, arena, &*expression),
            context,
            native: &*native,
            class_body: false,
            class: ptr::null(),
        }
        .bind_for_target(Node::from_root(&*target), ty);
    }
}

/// # Safety
/// C supplies a live file, if node and tree, and both callback tables.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_walk_if(
    context: Context,
    arena: *mut Arena,
    expression: *const ExpressionNative,
    native: *const Native,
    node: *const RawNode,
) {
    // SAFETY: The caller owns the file, tree, and callback tables.
    unsafe {
        Statement {
            expression: Expression::new(context, arena, &*expression),
            context,
            native: &*native,
            class_body: false,
            class: ptr::null(),
        }
        .walk_if(Node::from_root(&*node));
    }
}
