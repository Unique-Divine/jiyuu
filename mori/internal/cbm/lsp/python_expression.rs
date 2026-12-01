//! Infer Python expression types using the file's native scope and registry.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_alloc};
use crate::python_walk::dunder;

pub(crate) type Context = *mut c_void;
pub(crate) type Name = *const c_char;

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Kind(c_int);

impl Kind {
    pub(crate) const UNKNOWN: Self = Self(0);
    pub(crate) const NAMED: Self = Self(1);
    pub(crate) const BUILTIN: Self = Self(2);
    const TEMPLATE: Self = Self(3);
    const TUPLE: Self = Self(4);
    pub(crate) const UNION: Self = Self(5);
    const MODULE: Self = Self(6);
    const CALLABLE: Self = Self(7);
    const OPTIONAL: Self = Self(9);
}

#[repr(C)]
pub(crate) struct View {
    pub(crate) kind: Kind,
    pub(crate) name: Name,
    children: *const Type,
    count: c_int,
    returns: Type,
}

impl View {
    pub(crate) fn tuple_children(&self) -> &[Type] {
        if self.kind == Kind::TUPLE
            || (self.kind == Kind::TEMPLATE && self.name() == Some(c"tuple"))
        {
            self.children()
        } else {
            &[]
        }
    }

    pub(crate) fn name(&self) -> Option<&CStr> {
        // SAFETY: The native view lends a NUL-terminated name, when present.
        (!self.name.is_null()).then(|| unsafe { CStr::from_ptr(self.name) })
    }

    pub(crate) fn children(&self) -> &[Type] {
        if self.children.is_null() || self.count <= 0 {
            return &[];
        }
        // SAFETY: The native view lends exactly count initialized children.
        unsafe { std::slice::from_raw_parts(self.children, self.count as usize) }
    }
}

#[repr(C)]
struct Binding {
    ty: Type,
    callable: Name,
    present: bool,
}

#[repr(C)]
struct ModuleMember {
    function: Name,
    class: Name,
}

#[repr(C)]
pub(crate) struct Native {
    eval: unsafe extern "C" fn(Context, *const RawNode) -> Type,
    text: unsafe extern "C" fn(Context, *const RawNode) -> *mut c_char,
    view: unsafe extern "C" fn(Type) -> View,
    resolve_alias: unsafe extern "C" fn(Type) -> Type,
    binding: unsafe extern "C" fn(Context, Name) -> Binding,
    symbol: unsafe extern "C" fn(Context, Name, Name) -> Name,
    class_exists: unsafe extern "C" fn(Context, Name) -> bool,
    method: unsafe extern "C" fn(Context, Name, Name) -> Name,
    field: unsafe extern "C" fn(Context, Name, Name) -> Type,
    module_member: unsafe extern "C" fn(Context, Name, Name) -> ModuleMember,
    qualify: unsafe extern "C" fn(Context, Name, Name) -> Name,
    is_submodule: unsafe extern "C" fn(Context, Name) -> bool,
    return_type: unsafe extern "C" fn(Context, Name, Name) -> Type,
    annotation: unsafe extern "C" fn(Context, Name) -> Type,
    element: unsafe extern "C" fn(Context, Type) -> Type,
    make: unsafe extern "C" fn(Context, Kind, Name, *const Type, c_int) -> Type,
}

fn substitute_self(
    expression: &Expression<'_>,
    ty: Type,
    receiver: Name,
) -> Type {
    if ty.is_null() {
        return ty;
    }
    let view = expression.view(ty);
    if view.kind == Kind::NAMED
        && matches!(
            view.name().map(CStr::to_bytes),
            Some(b"Self" | b"typing.Self" | b"typing_extensions.Self")
        )
    {
        return expression.make(Kind::NAMED, receiver, &[]);
    }
    if view.kind != Kind::UNION {
        return ty;
    }

    let members = view.children();
    // SAFETY: The caller's arena is live. Fill the initialized prefix before handing it to C.
    unsafe {
        let substituted: *mut Type = cbm_arena_alloc(
            expression.arena,
            (members.len() + 1) * std::mem::size_of::<Type>(),
        )
        .cast();
        if substituted.is_null() {
            return ty;
        }
        for (index, &member) in members.iter().enumerate() {
            substituted
                .add(index)
                .write(substitute_self(expression, member, receiver));
        }
        expression.make(
            Kind::UNION,
            ptr::null(),
            std::slice::from_raw_parts(substituted, members.len()),
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_function_return(
    context: Context,
    arena: *mut Arena,
    native: &Native,
    returns: *const Type,
    receiver: Name,
) -> Type {
    if returns.is_null() {
        return unknown();
    }
    // SAFETY: The native function lends a NULL-terminated return array.
    unsafe {
        let mut count = 0;
        while !returns.add(count).read().is_null() {
            count += 1;
        }
        let expression = Expression::new(context, arena, native);
        let base = match count {
            0 => return unknown(),
            1 => returns.read(),
            _ => expression.make(
                Kind::TUPLE,
                ptr::null(),
                std::slice::from_raw_parts(returns, count),
            ),
        };
        if receiver.is_null() {
            base
        } else {
            substitute_self(&expression, base, receiver)
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_iterable_element(
    context: Context,
    arena: *mut Arena,
    native: &Native,
    ty: Type,
) -> Type {
    let expression = Expression::new(context, arena, native);
    let view = expression.view(ty);
    if view.kind != Kind::TEMPLATE {
        return unknown();
    }
    let Some(name) = view.name() else {
        return unknown();
    };
    let args = view.children();
    let Some(&first) = args.first() else {
        return unknown();
    };
    match name.to_bytes() {
        b"ItemsView" | b"dict_items" => {
            args.get(..2).map_or_else(unknown, |pair| {
                expression.make(Kind::TUPLE, ptr::null(), pair)
            })
        }
        b"tuple" if args.len() > 1 => {
            expression.make(Kind::UNION, ptr::null(), args)
        }
        // All other templates, including mapping keys, use the first argument.
        _ => first,
    }
}

unsafe extern "C" {
    fn atoi(input: Name) -> c_int;
}

pub(crate) struct Expression<'a> {
    context: Context,
    pub(crate) arena: *mut Arena,
    native: &'a Native,
}

pub(crate) fn unknown() -> Type {
    // SAFETY: The unknown type is a native static singleton.
    unsafe { cbm_type_unknown() }
}

impl<'a> Expression<'a> {
    pub(crate) fn new(
        context: Context,
        arena: *mut Arena,
        native: &'a Native,
    ) -> Self {
        Self {
            context,
            arena,
            native,
        }
    }

    pub(crate) fn annotation(&self, text: Name) -> Type {
        // SAFETY: C borrows the live annotation and file scope.
        unsafe { (self.native.annotation)(self.context, text) }
    }

    pub(crate) fn element(&self, ty: Type) -> Type {
        // SAFETY: C borrows the live type and file arena.
        unsafe { (self.native.element)(self.context, ty) }
    }

    pub(crate) fn eval(&self, node: Option<Node<'_>>) -> Type {
        // SAFETY: The caller keeps the context and the operand's tree alive.
        node.map_or_else(unknown, |node| unsafe {
            (self.native.eval)(self.context, node.as_raw())
        })
    }

    pub(crate) fn text(&self, node: Node<'_>) -> *mut c_char {
        // SAFETY: C copies the borrowed node text into the file arena.
        unsafe { (self.native.text)(self.context, node.as_raw()) }
    }

    pub(crate) fn view(&self, ty: Type) -> View {
        // SAFETY: The native view accepts arena types and null.
        unsafe { (self.native.view)(ty) }
    }

    pub(crate) fn make(
        &self,
        kind: Kind,
        name: Name,
        children: &[Type],
    ) -> Type {
        // SAFETY: Rust initialized every element and the native constructor
        // copies any child array or name it retains.
        unsafe {
            ffi_output::written(children.as_ptr(), children.len());
            (self.native.make)(
                self.context,
                kind,
                name,
                children.as_ptr(),
                children.len() as c_int,
            )
        }
    }

    fn builtin(&self, name: &CStr) -> Type {
        self.make(Kind::BUILTIN, name.as_ptr(), &[])
    }

    pub(crate) fn template(&self, name: &CStr, args: &[Type]) -> Type {
        self.make(Kind::TEMPLATE, name.as_ptr(), args)
    }

    pub(crate) fn qualified(&self, module: Name, member: Name) -> Name {
        // SAFETY: C copies the qualified spelling into the live arena.
        unsafe { (self.native.qualify)(self.context, module, member) }
    }

    pub(crate) fn returns(&self, function: Name, receiver: Name) -> Type {
        // SAFETY: The callback reads the named function from the live registry.
        unsafe { (self.native.return_type)(self.context, function, receiver) }
    }

    pub(crate) fn method(&self, ty: Name, member: Name) -> Option<Name> {
        // SAFETY: Both names are borrowed from the live arena or static text.
        let method = unsafe { (self.native.method)(self.context, ty, member) };
        (!method.is_null()).then_some(method)
    }

    fn tuple(&self, node: Node<'_>) -> Type {
        let count = node.named_child_count() as usize;
        if count == 0 {
            return self.builtin(c"tuple");
        }
        // SAFETY: C owns the arena, which allocates aligned type pointers.
        let children = unsafe {
            cbm_arena_alloc(self.arena, (count + 1) * size_of::<Type>())
                .cast::<Type>()
        };
        if children.is_null() {
            return self.builtin(c"tuple");
        }
        // SAFETY: The allocated array has a slot per child and a terminator.
        unsafe {
            for (index, child) in node.named_children().enumerate() {
                children.add(index).write(self.eval(Some(child)));
            }
            children.add(count).write(ptr::null());
            self.make(
                Kind::TUPLE,
                ptr::null(),
                std::slice::from_raw_parts(children, count),
            )
        }
    }

    fn collection(&self, node: Node<'_>, name: &CStr) -> Type {
        let Some(first) = node.named_children().next() else {
            return self.builtin(name);
        };
        let ty = self.eval(Some(first));
        if self.view(ty).kind == Kind::UNKNOWN {
            self.builtin(name)
        } else {
            self.template(name, &[ty])
        }
    }

    fn dictionary(&self, node: Node<'_>) -> Type {
        if let Some((key, value)) = node
            .named_children()
            .filter(|child| child.kind() == c"pair")
            .find_map(|pair| Some((pair.field(c"key")?, pair.field(c"value")?)))
        {
            let key = self.eval(Some(key));
            let value = self.eval(Some(value));
            if !key.is_null() && !value.is_null() {
                return self.template(c"dict", &[key, value]);
            }
        }
        self.builtin(c"dict")
    }

    fn binding(&self, name: Name) -> Binding {
        // SAFETY: C owns the current scope and the name is arena-backed.
        unsafe { (self.native.binding)(self.context, name) }
    }

    fn identifier_fallback(&self, name: Name) -> Type {
        // SAFETY: Both symbol queries borrow the live registry and name.
        unsafe {
            for module in [ptr::null(), c"builtins".as_ptr()] {
                let function = (self.native.symbol)(self.context, module, name);
                if !function.is_null() {
                    return self.returns(function, ptr::null());
                }
            }
            let qn = self.qualified(c"builtins".as_ptr(), name);
            if (self.native.class_exists)(self.context, qn) {
                return self.make(Kind::BUILTIN, name, &[]);
            }
        }
        unknown()
    }

    fn identifier(&self, node: Node<'_>) -> Type {
        let name = self.text(node);
        if name.is_null() {
            return unknown();
        }
        let binding = self.binding(name);
        if binding.present {
            return if binding.ty.is_null() {
                unknown()
            } else {
                binding.ty
            };
        }
        // SAFETY: text copied this identifier as a live C string.
        match unsafe { CStr::from_ptr(name) }.to_bytes() {
            b"True" | b"False" => self.builtin(c"bool"),
            b"None" => self.builtin(c"None"),
            _ => self.identifier_fallback(name),
        }
    }

    fn module_member(&self, module: Name, attr: Name) -> Option<Type> {
        // SAFETY: C borrows the registered module and the attribute name.
        let member =
            unsafe { (self.native.module_member)(self.context, module, attr) };
        if !member.function.is_null() {
            Some(self.returns(member.function, ptr::null()))
        } else if !member.class.is_null() {
            Some(self.make(Kind::NAMED, member.class, &[]))
        } else {
            None
        }
    }

    fn field(&self, ty: Name, attr: Name) -> Type {
        // SAFETY: C borrows the type name and the attribute name.
        unsafe { (self.native.field)(self.context, ty, attr) }
    }

    fn union_attribute(&self, obj: &View, name: Name) -> Type {
        let methods = obj.children().iter().filter_map(|&ty| {
            let member = self.view(ty);
            if member.kind != Kind::NAMED {
                return None;
            }
            self.method(member.name, name)
                .map(|target| (target, member.name))
        });
        if let Some((target, receiver)) = unique(methods) {
            return self.returns(target, receiver);
        }
        let fields = obj.children().iter().filter_map(|&ty| {
            let member = self.view(ty);
            if member.kind != Kind::NAMED {
                return None;
            }
            let field = self.field(member.name, name);
            (!field.is_null()).then_some(field)
        });
        if let Some(field) = unique(fields) {
            return field;
        }
        unknown()
    }

    fn attribute(&self, node: Node<'_>) -> Type {
        let (Some(object), Some(attr)) =
            (node.field(c"object"), node.field(c"attribute"))
        else {
            return unknown();
        };
        let object = self.eval(Some(object));
        // SAFETY: Alias resolution reads the live arena-owned type.
        let object = if object.is_null() {
            object
        } else {
            unsafe { (self.native.resolve_alias)(object) }
        };
        let name = self.text(attr);
        if name.is_null() || object.is_null() {
            return unknown();
        }
        let obj = self.view(object);
        match obj.kind {
            Kind::MODULE => {
                if let Some(member) = self.module_member(obj.name, name) {
                    return member;
                }
                let qn = self.qualified(obj.name, name);
                // SAFETY: C probes the live registry and accepts null.
                if unsafe { (self.native.is_submodule)(self.context, qn) } {
                    return self.make(Kind::MODULE, qn, &[]);
                }
            }
            Kind::NAMED => {
                if let Some(method) = self.method(obj.name, name) {
                    return self.returns(method, obj.name);
                }
                let field = self.field(obj.name, name);
                if !field.is_null() {
                    return field;
                }
            }
            Kind::BUILTIN | Kind::TEMPLATE if !obj.name.is_null() => {
                let receiver = self.qualified(c"builtins".as_ptr(), obj.name);
                let method = self.method(receiver, name).or_else(|| {
                    if obj.kind == Kind::TEMPLATE {
                        self.method(obj.name, name)
                    } else {
                        None
                    }
                });
                if let Some(method) = method {
                    return self.returns(method, receiver);
                }
            }
            Kind::UNION => return self.union_attribute(&obj, name),
            _ => {}
        }
        unknown()
    }

    fn binary(&self, node: Node<'_>) -> Type {
        let left = self.eval(node.field(c"left"));
        let ty = self.view(left);
        if ty.kind == Kind::NAMED
            && let Some(operator) = node.field(c"operator")
        {
            let operator = self.text(operator);
            // SAFETY: A present token is a live arena C string.
            if !operator.is_null()
                && let Some(method) = dunder(unsafe { CStr::from_ptr(operator) })
                && let Some(function) = self.method(ty.name, method.as_ptr())
            {
                return self.returns(function, ty.name);
            }
        }
        if left.is_null() { unknown() } else { left }
    }

    fn subscript(&self, node: Node<'_>) -> Type {
        let Some(value) = node.field(c"value") else {
            return unknown();
        };
        let container = self.eval(Some(value));
        let ty = self.view(container);
        if ty.kind == Kind::NAMED {
            if let Some(sub) = node.field(c"subscript")
                && sub.kind() == c"string"
            {
                let mut text = self.text(sub);
                if !text.is_null() {
                    // SAFETY: text is the arena's private writable copy.
                    let bytes = unsafe { CStr::from_ptr(text) }.to_bytes();
                    if let [quote @ (b'\'' | b'"'), .., end] = bytes
                        && quote == end
                    {
                        let len = bytes.len();
                        // SAFETY: Replace the closing quote in this copy.
                        unsafe {
                            text.add(len - 1).write(0);
                            text = text.add(1);
                        }
                    }
                    let field = self.field(ty.name, text);
                    if !field.is_null() {
                        return field;
                    }
                }
            }
            return unknown();
        }
        let args = ty.children();
        let Some(name) = ty.name().filter(|_| ty.kind == Kind::TEMPLATE) else {
            return unknown();
        };
        let Some(&first) = args.first() else {
            return unknown();
        };
        let sub = node.field(c"subscript");
        if sub.is_some_and(|sub| sub.kind() == c"slice") {
            return container;
        }
        match name.to_bytes() {
            b"dict" | b"Mapping" | b"MutableMapping" | b"defaultdict"
            | b"OrderedDict" | b"ChainMap" => args
                .get(1)
                .copied()
                .filter(|ty| !ty.is_null())
                .unwrap_or_else(unknown),
            b"tuple" => {
                if let Some(index) = sub.filter(|node| node.kind() == c"integer")
                {
                    let raw = self.text(index);
                    // SAFETY: atoi reads only the present C string copied by text.
                    if !raw.is_null()
                        && let Ok(index) = usize::try_from(unsafe { atoi(raw) })
                        && let Some(&elem) = args.get(index)
                    {
                        return elem;
                    }
                }
                if args.len() == 1 {
                    first
                } else {
                    self.make(Kind::UNION, ptr::null(), args)
                }
            }
            _ => first,
        }
    }

    fn container_method(
        &self,
        object: Node<'_>,
        attr: Node<'_>,
    ) -> Option<Type> {
        let object = self.eval(Some(object));
        let method = self.text(attr);
        let ty = self.view(object);
        if method.is_null() || ty.kind != Kind::TEMPLATE {
            return None;
        }
        let name = ty.name()?.to_bytes();
        let args = ty.children();
        // SAFETY: The method token is a live C string in the file arena.
        let method = unsafe { CStr::from_ptr(method) }.to_bytes();
        match (name, args) {
            (
                b"dict" | b"Mapping" | b"MutableMapping" | b"defaultdict"
                | b"OrderedDict",
                [key, value, ..],
            ) => match method {
                b"items" => Some(self.template(c"ItemsView", &[*key, *value])),
                b"keys" => Some(self.template(c"KeysView", &[*key])),
                b"values" => Some(self.template(c"ValuesView", &[*value])),
                b"get" => {
                    Some(self.make(Kind::OPTIONAL, ptr::null(), &[*value]))
                }
                b"pop" => Some(*value),
                b"copy" => Some(object),
                _ => None,
            },
            (b"list" | b"set" | b"frozenset" | b"deque", [first, ..]) => {
                match method {
                    b"copy" | b"__iter__" => Some(object),
                    b"pop" => Some(*first),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn typing_call(
        &self,
        node: Node<'_>,
        function: Node<'_>,
        kind: &CStr,
    ) -> Option<Type> {
        let name = match kind.to_bytes() {
            b"identifier" => self.text(function),
            b"attribute" => {
                let module = function.field(c"object")?;
                let attr = function.field(c"attribute")?;
                if module.kind() != c"identifier" {
                    return None;
                }
                let module = self.text(module);
                let name = self.text(attr);
                // SAFETY: A non-null result points to the copied C string.
                if module.is_null()
                    || unsafe { CStr::from_ptr(module) } != c"typing"
                {
                    return None;
                }
                name
            }
            _ => return None,
        };
        if name.is_null() {
            return None;
        }
        // SAFETY: The non-null name was copied into the file arena.
        let name = unsafe { CStr::from_ptr(name) };
        if name != c"cast" && name != c"assert_type" {
            return None;
        }
        let mut args = node.field(c"arguments")?.named_children();
        let first = args.next()?;
        args.next()?;
        if name == c"assert_type" {
            Some(self.eval(Some(first)))
        } else {
            let annotation = self.text(first);
            // SAFETY: C borrows the present annotation string and file scope.
            (!annotation.is_null()).then(|| unsafe {
                (self.native.annotation)(self.context, annotation)
            })
        }
    }

    fn call_identifier(&self, node: Node<'_>, function: Node<'_>) -> Type {
        let name = self.text(function);
        if name.is_null() {
            return unknown();
        }
        // SAFETY: text copied the identifier as a live C string.
        let spelling = unsafe { CStr::from_ptr(name) };
        if (spelling == c"next" || spelling == c"iter")
            && let Some(arg) = node
                .field(c"arguments")
                .and_then(|args| args.named_children().next())
        {
            let ty = self.eval(Some(arg));
            if spelling == c"iter" {
                return ty;
            }
            // SAFETY: The callback reads the live type and arena.
            let elem = unsafe { (self.native.element)(self.context, ty) };
            if self.view(elem).kind != Kind::UNKNOWN {
                return elem;
            }
        }
        let binding = self.binding(name);
        if !binding.callable.is_null() {
            return self.returns(binding.callable, ptr::null());
        }
        if binding.present {
            let ty = self.view(binding.ty);
            // SAFETY: The registry and type's name are live for the file.
            if ty.kind == Kind::NAMED
                && unsafe { (self.native.class_exists)(self.context, ty.name) }
            {
                return binding.ty;
            }
            return callable_return(&ty).unwrap_or_else(unknown);
        }
        self.identifier_fallback(name)
    }

    fn call(&self, node: Node<'_>) -> Type {
        let Some(function) = node.field(c"function") else {
            return unknown();
        };
        let kind = function.kind();
        let receiver = (kind == c"attribute")
            .then(|| {
                Some((function.field(c"object")?, function.field(c"attribute")?))
            })
            .flatten();
        if let Some((object, attr)) = receiver
            && let Some(result) = self.container_method(object, attr)
        {
            return result;
        }
        if let Some(ty) = self.typing_call(node, function, kind) {
            return ty;
        }
        match kind.to_bytes() {
            b"identifier" => self.call_identifier(node, function),
            b"call" | b"parenthesized_expression" | b"lambda" => {
                callable_return(&self.view(self.eval(Some(function))))
                    .unwrap_or_else(unknown)
            }
            b"attribute" => {
                let Some((object, attr)) = receiver else {
                    return unknown();
                };
                let object = self.eval(Some(object));
                let name = self.text(attr);
                if object.is_null() || name.is_null() {
                    return unknown();
                }
                let ty = self.view(object);
                match ty.kind {
                    Kind::NAMED => self
                        .method(ty.name, name)
                        .map_or_else(unknown, |method| {
                            self.returns(method, ty.name)
                        }),
                    Kind::MODULE => {
                        self.module_member(ty.name, name).unwrap_or_else(unknown)
                    }
                    _ => unknown(),
                }
            }
            _ => unknown(),
        }
    }

    fn infer(&self, node: Node<'_>) -> Type {
        match node.kind().to_bytes() {
            b"integer" => self.builtin(c"int"),
            b"float" => self.builtin(c"float"),
            b"string" | b"concatenated_string" => self.builtin(c"str"),
            b"true"
            | b"false"
            | b"comparison_operator"
            | b"boolean_operator"
            | b"not_operator" => self.builtin(c"bool"),
            b"none" => self.builtin(c"None"),
            b"list_comprehension" => self.builtin(c"list"),
            b"dictionary_comprehension" => self.builtin(c"dict"),
            b"set_comprehension" => self.builtin(c"set"),
            b"generator_expression" => self.builtin(c"generator"),
            b"tuple" => self.tuple(node),
            b"list" => self.collection(node, c"list"),
            b"set" => self.collection(node, c"set"),
            b"dictionary" => self.dictionary(node),
            b"identifier" => self.identifier(node),
            b"attribute" => self.attribute(node),
            b"call" => self.call(node),
            b"binary_operator" => self.binary(node),
            b"conditional_expression" => {
                let mut children = node.named_children();
                let first = children.next();
                if children.next().is_none() {
                    return unknown();
                }
                let then = self.eval(first);
                let otherwise = self.eval(children.next());
                self.make(Kind::UNION, ptr::null(), &[then, otherwise])
            }
            b"parenthesized_expression" | b"await" | b"await_expression" => {
                self.eval(node.named_children().next())
            }
            b"subscript" => self.subscript(node),
            _ => unknown(),
        }
    }
}

fn unique<T>(items: impl Iterator<Item = T>) -> Option<T> {
    let (count, last) =
        items.fold((0, None), |(count, _), item| (count + 1, Some(item)));
    if count == 1 { last } else { None }
}

fn callable_return(ty: &View) -> Option<Type> {
    match ty.kind {
        Kind::CALLABLE => Some(if ty.returns.is_null() {
            unknown()
        } else {
            ty.returns
        }),
        Kind::TEMPLATE if ty.name() == Some(c"Callable") => {
            ty.children().last().copied()
        }
        _ => None,
    }
}

/// # Safety
/// C lends a live node and tree, file context and arena, and native callbacks
/// for the duration of inference.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_eval_uncached(
    context: Context,
    arena: *mut Arena,
    native: *const Native,
    node: *const RawNode,
) -> Type {
    // SAFETY: C supplies the live node and native callback table.
    unsafe {
        if context.is_null() || (*node).is_null() {
            return unknown();
        }
        Expression {
            context,
            arena,
            native: &*native,
        }
        .infer(Node::from_root(&*node))
    }
}
