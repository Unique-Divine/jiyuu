//! Walk Python function and class definitions in their lexical scopes.

use std::ffi::{CStr, c_int, c_void};
use std::ptr;

use crate::go_eval::native::Type;
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::Arena;
use crate::python_expression::{
    Context, Expression, Kind, Name, Native as ExpressionNative, unknown,
};

type Scope = *mut c_void;

const FUNCTION: c_int = 0;
const CLASS_METHODS: c_int = 1;
const CLASS_BODY: c_int = 2;
const DECORATORS: c_int = 3;

#[repr(C)]
struct State {
    current_function: Name,
    current_class: Name,
    class_outer: Scope,
    class_body: Name,
    module: Name,
    file_module: Name,
}

#[repr(C)]
struct FunctionFrame {
    scope: Scope,
    function: Name,
}

#[repr(C)]
struct ClassFrame {
    scope: Scope,
    outer: Scope,
    class_body: Name,
    comprehension: bool,
    active: bool,
}

#[repr(C)]
struct Native {
    state: unsafe extern "C" fn(Context) -> State,
    failed: unsafe extern "C" fn(Context) -> bool,
    max_depth: unsafe extern "C" fn() -> c_int,
    walk: unsafe extern "C" fn(Context, *const RawNode),
    bind: unsafe extern "C" fn(Context, Name, Type, Name),
    local: unsafe extern "C" fn(Context, Name) -> bool,
    class: unsafe extern "C" fn(Context, Name) -> Name,
    callable: unsafe extern "C" fn(Context, Name) -> Name,
    disable_proof: unsafe extern "C" fn(Context),
    field: unsafe extern "C" fn(Context, Name, Name, Type),
    enter_function: unsafe extern "C" fn(Context, Name) -> FunctionFrame,
    leave_function: unsafe extern "C" fn(Context, *const FunctionFrame),
    set_class: unsafe extern "C" fn(Context, Name) -> Name,
    enter_body: unsafe extern "C" fn(Context, Name) -> ClassFrame,
    leave_body: unsafe extern "C" fn(Context, *const ClassFrame),
}

struct Definitions<'a> {
    expression: Expression<'a>,
    context: Context,
    native: &'a Native,
}

fn spelling_is(name: Name, expected: &CStr) -> bool {
    // SAFETY: Every non-null name is a live C string from the file arena.
    !name.is_null() && unsafe { CStr::from_ptr(name) } == expected
}

fn nonempty(name: Name) -> bool {
    // SAFETY: A present name was copied by the native text helper.
    !name.is_null() && unsafe { *name } != 0
}

fn unwrap_definition(node: Node<'_>) -> Option<Node<'_>> {
    if node.kind() == c"decorated_definition" {
        node.field(c"definition")
    } else {
        Some(node)
    }
}

impl Definitions<'_> {
    fn state(&self) -> State {
        // SAFETY: C lends the current names and class frame from the live file.
        unsafe { (self.native.state)(self.context) }
    }

    fn failed(&self) -> bool {
        // SAFETY: C lends the file context for the whole walk.
        unsafe { (self.native.failed)(self.context) }
    }

    fn walk(&self, node: Node<'_>) {
        // SAFETY: The node borrows the live tree of this file.
        unsafe { (self.native.walk)(self.context, node.as_raw()) };
    }

    fn text(&self, node: Option<Node<'_>>) -> Name {
        node.map_or(ptr::null(), |n| self.expression.text(n))
    }

    fn bind(&self, name: Name, ty: Type, callable: Name) {
        // SAFETY: The scope and its borrowed names and types belong to this file.
        unsafe { (self.native.bind)(self.context, name, ty, callable) };
    }

    fn qualify(&self, container: Name, name: Name, module: Name) -> Name {
        self.expression.qualified(
            if container.is_null() {
                module
            } else {
                container
            },
            name,
        )
    }

    fn bind_parameters(&self, params: Node<'_>) {
        for param in params.named_children() {
            let kind = param.kind();
            let mut annotation = None;
            let mut name = match kind.to_bytes() {
                b"identifier" => Some(param),
                b"typed_parameter" | b"typed_default_parameter" => {
                    annotation = param.field(c"type");
                    param.named_children().next()
                }
                b"default_parameter" => param.field(c"name"),
                b"list_splat_pattern" | b"dictionary_splat_pattern" => {
                    param.named_children().next()
                }
                _ => None,
            };
            let mut splat = None;
            if kind == c"typed_parameter"
                && let Some(first) = name
                && matches!(
                    first.kind().to_bytes(),
                    b"list_splat_pattern" | b"dictionary_splat_pattern"
                )
            {
                splat = Some(first.kind());
                name = first.named_children().next().or(name);
            }
            let name = self.text(name);
            if name.is_null() {
                continue;
            }
            let mut ty = annotation.map_or_else(unknown, |node| {
                self.expression.annotation(self.text(Some(node)))
            });
            if self.expression.view(ty).kind != Kind::UNKNOWN {
                match splat.map(CStr::to_bytes) {
                    Some(b"list_splat_pattern") => {
                        ty = self.expression.template(c"tuple", &[ty]);
                    }
                    Some(b"dictionary_splat_pattern") => {
                        let key = self.expression.make(
                            Kind::BUILTIN,
                            c"str".as_ptr(),
                            &[],
                        );
                        ty = self.expression.template(c"dict", &[key, ty]);
                    }
                    _ => {}
                }
            }
            self.bind(name, ty, ptr::null());
        }
    }

    fn bind_local(&self, def: Node<'_>, class: bool) {
        let name = self.text(def.field(c"name"));
        let function = self.state().current_function;
        // SAFETY: Lookups and proof changes use the live file context.
        unsafe {
            if !nonempty(name) || function.is_null() {
                (self.native.disable_proof)(self.context);
                return;
            }
            if (self.native.local)(self.context, name) {
                return;
            }
            let qn = self.expression.qualified(function, name);
            if qn.is_null() {
                (self.native.disable_proof)(self.context);
                self.bind(name, unknown(), ptr::null());
            } else if class {
                let ty = if (self.native.class)(self.context, qn).is_null() {
                    unknown()
                } else {
                    self.expression.make(Kind::NAMED, qn, &[])
                };
                self.bind(name, ty, ptr::null());
            } else {
                let callable = (self.native.callable)(self.context, qn);
                self.bind(name, unknown(), callable);
            }
        }
    }

    fn visit_locals(&self, block: Node<'_>, bind: bool, depth: c_int) {
        // SAFETY: The native depth limit applies to every file walk.
        if self.failed() || depth >= unsafe { (self.native.max_depth)() } {
            return;
        }
        for child in block.named_children() {
            if self.failed() {
                break;
            }
            let Some(def) = unwrap_definition(child) else {
                continue;
            };
            match def.kind().to_bytes() {
                b"function_definition" if bind => self.bind_local(def, false),
                b"class_definition" if bind => self.bind_local(def, true),
                b"function_definition" => {
                    self.function(def, self.state().current_function)
                }
                b"class_definition" => {
                    self.class_methods(def, self.state().current_function)
                }
                b"block"
                | b"if_statement"
                | b"elif_clause"
                | b"else_clause"
                | b"for_statement"
                | b"while_statement"
                | b"try_statement"
                | b"except_clause"
                | b"except_group_clause"
                | b"finally_clause"
                | b"with_statement"
                | b"match_statement"
                | b"case_clause" => {
                    self.visit_locals(child, bind, depth + 1);
                }
                _ => {}
            }
        }
    }

    fn function(&self, node: Node<'_>, container: Name) {
        if self.failed() {
            return;
        }
        let name = self.text(node.field(c"name"));
        if !nonempty(name) {
            return;
        }
        let qn = self.qualify(container, name, self.state().module);
        // SAFETY: The caller owns the function scope and its previous frame.
        let frame = unsafe { (self.native.enter_function)(self.context, qn) };
        if let Some(params) = node.field(c"parameters") {
            self.bind_parameters(params);
        }
        let class = self.state().current_class;
        if !class.is_null() {
            for receiver in [c"self", c"cls"] {
                self.bind(
                    receiver.as_ptr(),
                    self.expression.make(Kind::NAMED, class, &[]),
                    ptr::null(),
                );
            }
        }
        if let Some(body) = node.field(c"body") {
            self.visit_locals(body, true, 0);
            self.walk(body);
            self.visit_locals(body, false, 0);
        }
        // SAFETY: The frame came from this context and remains live.
        unsafe { (self.native.leave_function)(self.context, &frame) };
    }

    fn decorators(&self, node: Node<'_>) {
        if self.failed() {
            return;
        }
        for child in node
            .named_children()
            .filter(|child| child.kind() == c"decorator")
        {
            if self.failed() {
                break;
            }
            self.walk(child);
        }
    }

    fn bind_class_definition(&self, node: Node<'_>) {
        if self.failed() {
            return;
        }
        let Some(def) = unwrap_definition(node) else {
            return;
        };
        let class = def.kind() == c"class_definition";
        if !class && def.kind() != c"function_definition" {
            return;
        }
        let name = self.text(def.field(c"name"));
        // SAFETY: The callbacks borrow the live names and scope.
        unsafe {
            if !nonempty(name) {
                (self.native.disable_proof)(self.context);
                return;
            }
            let container = self.state().class_body;
            let qn = if container.is_null() {
                ptr::null()
            } else {
                self.expression.qualified(container, name)
            };
            if class {
                let class = if qn.is_null() {
                    ptr::null()
                } else {
                    (self.native.class)(self.context, qn)
                };
                let ty = if class.is_null() {
                    unknown()
                } else {
                    self.expression.make(Kind::NAMED, class, &[])
                };
                self.bind(name, ty, ptr::null());
            } else {
                let callable = if !qn.is_null() {
                    (self.native.callable)(self.context, qn)
                } else {
                    ptr::null()
                };
                let callable = if node.kind() == c"decorated_definition" {
                    ptr::null()
                } else {
                    callable
                };
                self.bind(name, unknown(), callable);
            }
        }
    }

    fn class_body(&self, node: Node<'_>) {
        if self.failed() {
            return;
        }
        if let Some(bases) = node.field(c"superclasses") {
            self.walk(bases);
        }
        let Some(body) = node.field(c"body").filter(|_| !self.failed()) else {
            return;
        };
        let name = self.text(node.field(c"name"));
        let state = self.state();
        let mut qn = ptr::null();
        if nonempty(name) {
            if !state.class_outer.is_null() {
                if !state.class_body.is_null() {
                    qn = self.expression.qualified(state.class_body, name);
                }
            } else if !state.module.is_null()
                && !state.current_function.is_null()
                && !state.file_module.is_null()
                // SAFETY: Both pointers name live arena C strings.
                && unsafe {
                    CStr::from_ptr(state.current_function) == CStr::from_ptr(state.file_module)
                }
            {
                qn = self.expression.qualified(state.module, name);
            }
        }
        // SAFETY: The native owner creates the class scope and saves the old one.
        let frame = unsafe { (self.native.enter_body)(self.context, qn) };
        if !frame.active {
            return;
        }
        for statement in body.named_children() {
            if self.failed() {
                break;
            }
            self.walk(statement);
            self.bind_class_definition(statement);
        }
        // SAFETY: The frame came from this context and remains live.
        unsafe { (self.native.leave_body)(self.context, &frame) };
    }

    fn class_field(&self, node: Node<'_>) {
        if node.kind() != c"expression_statement" {
            return;
        }
        let Some(assignment) = node.named_children().next() else {
            return;
        };
        if assignment.kind() != c"assignment" {
            return;
        }
        let (Some(left), Some(annotation)) =
            (assignment.field(c"left"), assignment.field(c"type"))
        else {
            return;
        };
        if left.kind() == c"identifier" {
            let name = self.text(Some(left));
            let annotation = self.text(Some(annotation));
            if !name.is_null() && !annotation.is_null() {
                let ty = self.expression.annotation(annotation);
                // SAFETY: The field and type belong to the current file.
                unsafe {
                    (self.native.field)(
                        self.context,
                        self.state().current_class,
                        name,
                        ty,
                    )
                };
            }
        }
    }

    fn init_method(&self, node: Node<'_>) -> bool {
        let name = self.text(node.field(c"name"));
        spelling_is(name, c"__init__") || spelling_is(name, c"__post_init__")
    }

    fn class_methods(&self, node: Node<'_>, container: Name) {
        if self.failed() {
            return;
        }
        let name = self.text(node.field(c"name"));
        if !nonempty(name) {
            return;
        }
        let class = self.qualify(container, name, self.state().module);
        // SAFETY: C owns the enclosing class binding and saves the prior name.
        let saved = unsafe { (self.native.set_class)(self.context, class) };
        if let Some(body) = node.field(c"body") {
            for child in body.named_children() {
                self.class_field(child);
            }
            for def in body.named_children().filter_map(unwrap_definition) {
                if def.kind() == c"function_definition" && self.init_method(def)
                {
                    self.function(def, self.state().current_class);
                }
            }
            for def in body.named_children().filter_map(unwrap_definition) {
                match def.kind().to_bytes() {
                    b"function_definition" if !self.init_method(def) => {
                        self.function(def, self.state().current_class);
                    }
                    b"class_definition" => {
                        self.class_methods(def, self.state().current_class)
                    }
                    _ => {}
                }
            }
        }
        // SAFETY: C restores the live prior name obtained above.
        unsafe { (self.native.set_class)(self.context, saved) };
    }
}

/// # Safety
/// C supplies a live context, arena, node and tree, and both callback tables.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_walk_definition(
    context: Context,
    arena: *mut Arena,
    expression: *const ExpressionNative,
    native: *const Native,
    node: *const RawNode,
    container: Name,
    operation: c_int,
) {
    // SAFETY: The caller lends the file, tree, and callback tables.
    unsafe {
        if context.is_null() || (*node).is_null() {
            return;
        }
        let definitions = Definitions {
            expression: Expression::new(context, arena, &*expression),
            context,
            native: &*native,
        };
        let node = Node::from_root(&*node);
        match operation {
            FUNCTION => definitions.function(node, container),
            CLASS_METHODS => definitions.class_methods(node, container),
            CLASS_BODY => definitions.class_body(node),
            DECORATORS => definitions.decorators(node),
            _ => {}
        }
    }
}
