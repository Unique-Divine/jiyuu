//! Replay module bindings and join possible binding effects in source order.

use std::ffi::{CStr, c_int, c_void};
use std::ptr;

use crate::go_eval::native::Type;
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_alloc, cbm_arena_sprintf};
use crate::python_expression::{
    Context, Expression, Name, Native as ExpressionNative, unknown,
};
use crate::python_import_binding::module as from_module;

type Scope = *mut c_void;
type Visit = unsafe extern "C" fn(Context, *const RawNode);

const EFFECT_DEPTH_LIMIT: c_int = 64;

#[repr(C)]
struct Native {
    failed: unsafe extern "C" fn(Context) -> bool,
    bind: unsafe extern "C" fn(Context, Name, Type, Name),
    disable_proof: unsafe extern "C" fn(Context),
    wildcard: unsafe extern "C" fn(Context),
    import_name: unsafe extern "C" fn(Context, *const RawNode, bool) -> Name,
    replay_local: unsafe extern "C" fn(Context, *const RawNode, Name, *mut u8),
    bind_function: Visit,
    bind_class: Visit,
    execute_class: Visit,
    decorators: Visit,
    walk: Visit,
    function_body: Visit,
    class_methods: Visit,
    annotation_frame: unsafe extern "C" fn(Context) -> bool,
    use_annotation_frame: unsafe extern "C" fn(Context) -> Scope,
    use_runtime_frame: unsafe extern "C" fn(Context, Scope),
}

struct Module<'a> {
    expression: Expression<'a>,
    context: Context,
    native: &'a Native,
}

fn first_named(node: Node<'_>) -> Option<Node<'_>> {
    node.named_children().next()
}

fn is_import(node: Node<'_>) -> bool {
    matches!(
        node.kind().to_bytes(),
        b"import_statement" | b"import_from_statement"
    )
}

fn annotation_only(node: Node<'_>) -> bool {
    let mut children = node.named_children();
    let Some(expr) = children.next() else {
        return false;
    };
    children.next().is_none()
        && expr.kind() == c"assignment"
        && expr.field(c"type").is_some()
        && expr.field(c"right").is_none()
}

impl Module<'_> {
    fn failed(&self) -> bool {
        // SAFETY: C owns the live context.
        unsafe { (self.native.failed)(self.context) }
    }

    fn visit(&self, node: Node<'_>, visit: Visit) {
        // SAFETY: C owns the file; the node borrows its live tree.
        unsafe { visit(self.context, node.as_raw()) };
    }

    fn forget(&self, name: Name) {
        // SAFETY: C borrows this name and updates the file's current scope.
        unsafe {
            (self.native.bind)(self.context, name, unknown(), ptr::null())
        };
    }

    fn incomplete(&self) {
        // SAFETY: The proof flag belongs to the file's context.
        unsafe { (self.native.disable_proof)(self.context) };
    }

    fn effect_node<'a>(
        &self,
        node: Option<Node<'a>>,
        depth: c_int,
    ) -> Option<Node<'a>> {
        let node = node?;
        if depth > EFFECT_DEPTH_LIMIT {
            self.incomplete();
            return None;
        }
        Some(node)
    }

    fn target(&self, node: Option<Node<'_>>, depth: c_int) {
        let Some(node) = self.effect_node(node, depth) else {
            return;
        };
        match node.kind().to_bytes() {
            b"identifier" => {
                let name = self.expression.text(node);
                if name.is_null() {
                    self.incomplete();
                } else {
                    self.forget(name);
                }
            }
            b"attribute" | b"subscript" => {}
            b"dotted_name" => {
                let mut children = node.named_children();
                let first = children.next();
                if children.next().is_none() {
                    self.target(first, depth + 1);
                }
            }
            _ => {
                for child in node.named_children() {
                    self.target(Some(child), depth + 1);
                }
            }
        }
    }

    fn required_target(&self, node: Option<Node<'_>>, depth: c_int) {
        if node.is_some() {
            self.target(node, depth);
        } else {
            self.incomplete();
        }
    }

    fn walrus(&self, node: Option<Node<'_>>, depth: c_int) {
        let Some(node) = self.effect_node(node, depth) else {
            return;
        };
        match node.kind().to_bytes() {
            b"lambda" | b"function_definition" | b"class_definition" => return,
            b"named_expression" | b"assignment_expression" => {
                self.required_target(
                    node.field(c"name").or_else(|| node.field(c"left")),
                    depth + 1,
                );
            }
            _ => {}
        }
        for child in node.named_children() {
            self.walrus(Some(child), depth + 1);
        }
    }

    fn pattern(&self, node: Node<'_>, depth: c_int) {
        if self.effect_node(Some(node), depth).is_none() {
            return;
        }
        match node.kind().to_bytes() {
            b"class_pattern" => {
                for child in node.named_children().skip(1) {
                    self.pattern(child, depth + 1);
                }
            }
            b"keyword_pattern" => {
                if let Some(last) = node.named_children().last() {
                    self.pattern(last, depth + 1);
                }
            }
            b"attribute" => {}
            b"dotted_name" => {
                let mut children = node.named_children();
                let first = children.next();
                if children.next().is_none() {
                    self.target(first, depth + 1);
                }
            }
            b"identifier" => self.target(Some(node), depth + 1),
            _ => {
                for child in node.named_children() {
                    self.pattern(child, depth + 1);
                }
            }
        }
    }

    fn import_items(&self, node: Node<'_>, consume: impl Fn(Name)) {
        let from_import = node.kind() == c"import_from_statement";
        let module = if from_import { from_module(node) } else { None };
        for item in node.named_children() {
            if module.is_some_and(|module| item.same_as(module)) {
                continue;
            }
            // SAFETY: The import item belongs to the file's live source.
            let local = unsafe {
                (self.native.import_name)(
                    self.context,
                    item.as_raw(),
                    from_import,
                )
            };
            if !local.is_null() {
                consume(local);
            } else if matches!(
                item.kind().to_bytes(),
                b"aliased_import" | b"identifier" | b"dotted_name"
            ) {
                self.incomplete();
            }
        }
    }

    fn wildcard(&self, node: Node<'_>) -> bool {
        if node
            .named_children()
            .any(|child| child.kind() == c"wildcard_import")
        {
            // SAFETY: C owns the current scope and registry.
            unsafe { (self.native.wildcard)(self.context) };
            true
        } else {
            false
        }
    }

    fn replay_import(&self, node: Node<'_>, consumed: *mut u8) {
        if !self.wildcard(node) {
            // SAFETY: C owns the row-consumption array, if present.
            self.import_items(node, |local| unsafe {
                (self.native.replay_local)(
                    self.context,
                    node.as_raw(),
                    local,
                    consumed,
                );
            });
        }
    }

    fn write_and_walk(
        &self,
        binding: Option<Node<'_>>,
        value: Option<Node<'_>>,
        depth: c_int,
    ) {
        self.target(binding, depth);
        self.invalidate(value, depth);
    }

    fn walk_except_target(
        &self,
        node: Node<'_>,
        target: Option<Node<'_>>,
        depth: c_int,
    ) {
        self.target(target, depth);
        for child in node.named_children() {
            if !target.is_some_and(|target| child.same_as(target)) {
                self.invalidate(Some(child), depth);
            }
        }
    }

    fn match_statement(&self, node: Node<'_>, depth: c_int) {
        self.invalidate(node.field(c"subject"), depth);
        let Some(body) = node.field(c"body") else {
            return;
        };
        for case in body
            .named_children()
            .filter(|child| child.kind() == c"case_clause")
        {
            let mut pattern = None;
            for child in case.named_children() {
                if pattern.is_none() && child.kind() != c"block" {
                    pattern = Some(child);
                    self.pattern(child, depth);
                } else if !pattern.is_some_and(|pattern| child.same_as(pattern))
                {
                    self.invalidate(Some(child), depth);
                }
            }
        }
    }

    fn invalidate(&self, node: Option<Node<'_>>, depth: c_int) {
        let Some(node) = self.effect_node(node, depth) else {
            return;
        };
        let below = depth + 1;
        match node.kind().to_bytes() {
            b"lambda" => {}
            b"list_comprehension"
            | b"set_comprehension"
            | b"dictionary_comprehension"
            | b"generator_expression" => self.walrus(Some(node), below),
            b"type_alias_statement" => {
                self.required_target(
                    node.field(c"left").or_else(|| first_named(node)),
                    below,
                );
            }
            b"function_definition" | b"class_definition" => {
                self.required_target(node.field(c"name"), below);
            }
            b"decorated_definition" => {
                if let Some(definition) = node.field(c"definition") {
                    self.invalidate(Some(definition), below);
                } else {
                    self.incomplete();
                }
            }
            b"import_statement" | b"import_from_statement" => {
                if !self.wildcard(node) {
                    self.import_items(node, |local| self.forget(local));
                }
            }
            b"assignment" => {
                if let Some(value) = node.field(c"right") {
                    self.write_and_walk(node.field(c"left"), Some(value), below);
                }
            }
            b"augmented_assignment" => {
                self.write_and_walk(
                    node.field(c"left"),
                    node.field(c"right"),
                    below,
                );
            }
            b"named_expression" | b"assignment_expression" => self
                .write_and_walk(
                    node.field(c"name").or_else(|| node.field(c"left")),
                    node.field(c"value").or_else(|| node.field(c"right")),
                    below,
                ),
            b"delete_statement" => {
                for child in node.named_children() {
                    self.target(Some(child), below);
                }
            }
            b"for_statement" => {
                self.walk_except_target(node, node.field(c"left"), below)
            }
            b"as_pattern" => {
                let alias = node.field(c"alias").or_else(|| {
                    let mut children = node.named_children();
                    children.next()?;
                    children.last()
                });
                self.walk_except_target(node, alias, below);
            }
            b"match_statement" => self.match_statement(node, below),
            _ => {
                for child in node.named_children() {
                    self.invalidate(Some(child), below);
                }
            }
        }
    }

    fn type_checking_body<'a>(&self, node: Node<'a>) -> Option<Node<'a>> {
        if node.kind() != c"if_statement" {
            return None;
        }
        let condition = node.field(c"condition")?;
        let name = if condition.kind() == c"attribute" {
            condition.field(c"attribute")?
        } else {
            condition
        };
        if name.kind() != c"identifier" {
            return None;
        }
        let name = self.expression.text(name);
        // SAFETY: A non-null name is a live copy in the file arena.
        if name.is_null() || unsafe { CStr::from_ptr(name) } != c"TYPE_CHECKING"
        {
            return None;
        }
        node.field(c"consequence")
    }

    fn annotation_imports(&self, body: Node<'_>, consumed: *mut u8) {
        // SAFETY: C owns and lazily creates the annotation-only scope.
        unsafe {
            if !(self.native.annotation_frame)(self.context) {
                return;
            }
            for item in body.named_children() {
                if self.failed() {
                    break;
                }
                if is_import(item) {
                    let saved = (self.native.use_annotation_frame)(self.context);
                    self.replay_import(item, consumed);
                    (self.native.use_runtime_frame)(self.context, saved);
                }
            }
        }
    }

    fn class(&self, node: Node<'_>) {
        self.visit(node, self.native.execute_class);
        if !self.failed() {
            self.visit(node, self.native.bind_class);
        }
    }

    fn replay(&self, root: Node<'_>, consumed: *mut u8) {
        for statement in root.named_children() {
            if self.failed() {
                break;
            }
            match statement.kind().to_bytes() {
                b"import_statement" | b"import_from_statement" => {
                    self.replay_import(statement, consumed)
                }
                b"function_definition" => {
                    self.visit(statement, self.native.bind_function)
                }
                b"class_definition" => self.class(statement),
                b"decorated_definition" => {
                    self.visit(statement, self.native.decorators);
                    if !self.failed()
                        && let Some(definition) = statement.field(c"definition")
                    {
                        match definition.kind().to_bytes() {
                            b"function_definition" => {
                                self.visit(definition, self.native.bind_function)
                            }
                            b"class_definition" => self.class(definition),
                            _ => {}
                        }
                    }
                }
                b"expression_statement" => {
                    self.walrus(Some(statement), 0);
                    if !annotation_only(statement) {
                        self.visit(statement, self.native.walk);
                    }
                }
                _ => {
                    self.invalidate(Some(statement), 0);
                    if let Some(body) = self.type_checking_body(statement) {
                        self.annotation_imports(body, consumed);
                    }
                }
            }
        }
        for statement in root.named_children() {
            if self.failed() {
                break;
            }
            let definition = if statement.kind() == c"decorated_definition" {
                let Some(definition) = statement.field(c"definition") else {
                    continue;
                };
                definition
            } else {
                statement
            };
            match definition.kind().to_bytes() {
                b"function_definition" => {
                    self.visit(definition, self.native.function_body)
                }
                b"class_definition" => {
                    self.visit(definition, self.native.class_methods)
                }
                _ => {}
            }
        }
    }
}

/// # Safety
/// C lends the live file, root and tree, callback tables, and optional import
/// consumption array for the duration of the replay.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_replay_module(
    context: Context,
    arena: *mut Arena,
    expression: *const ExpressionNative,
    native: *const Native,
    root: *const RawNode,
    consumed: *mut u8,
) {
    // SAFETY: The caller owns all arguments and the source tree.
    unsafe {
        Module {
            expression: Expression::new(context, arena, &*expression),
            context,
            native: &*native,
        }
        .replay(Node::from_root(&*root), consumed);
    }
}

#[repr(C)]
struct Setup {
    classify: Visit,
    external: Visit,
    swap_caller: unsafe extern "C" fn(Context, Name) -> Name,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_run_module(
    context: Context,
    arena: *mut Arena,
    file_module: Name,
    imports: c_int,
    expression: *const ExpressionNative,
    native: *const Native,
    root: *const RawNode,
    setup: &Setup,
) {
    // SAFETY: The file lends its live tree, context, arena, and callback tables.
    unsafe {
        (setup.classify)(context, root);
        (setup.external)(context, root);
        let consumed = if imports > 0 {
            let consumed = cbm_arena_alloc(arena, imports as usize).cast::<u8>();
            if !consumed.is_null() {
                consumed.write_bytes(0, imports as usize);
            }
            consumed
        } else {
            ptr::null_mut()
        };
        // Cross-file APIs may lend a temporary module name. Published calls need an arena copy.
        let caller = cbm_arena_sprintf(arena, c"%s".as_ptr(), file_module);
        let previous = (setup.swap_caller)(context, caller);
        mori_py_replay_module(
            context, arena, expression, native, root, consumed,
        );
        (setup.swap_caller)(context, previous);
    }
}

/// # Safety
/// C lends the live file, target and tree, and callback tables.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_invalidate_possible_bindings(
    context: Context,
    arena: *mut Arena,
    expression: *const ExpressionNative,
    native: *const Native,
    root: *const RawNode,
    depth: c_int,
) {
    // SAFETY: The caller owns all arguments and the source tree.
    unsafe {
        if context.is_null() || (*root).is_null() {
            return;
        }
        Module {
            expression: Expression::new(context, arena, &*expression),
            context,
            native: &*native,
        }
        .invalidate(Some(Node::from_root(&*root)), depth);
    }
}
