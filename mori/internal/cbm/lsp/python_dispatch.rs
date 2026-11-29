//! Track and expand lambdas and string-keyed dispatch dictionaries in the Python resolver.

use std::{
    ffi::{CStr, c_char, c_int, c_void},
    ptr,
};

use crate::{
    ffi_output,
    go_eval::native::Type,
    native_tree::{BorrowedNode as Node, RawNode},
    native_type_registry::{Arena, cbm_arena_alloc},
    node_helpers::cbm_arena_strndup,
    python_expression::{Context, Expression, Native as ExpressionNative},
};

type Name = *const c_char;
type Scope = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct Lambda {
    name: Name,
    node: RawNode,
    expanding: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DictEntry {
    variable: Name,
    key: Name,
    target: Name,
}

#[repr(C)]
struct Rows<T> {
    items: *mut T,
    count: c_int,
    capacity: c_int,
}

impl<T: Copy> Rows<T> {
    unsafe fn grow_if_full(
        &mut self,
        arena: *mut Arena,
        initial: c_int,
    ) -> bool {
        if self.count < self.capacity {
            return true;
        }
        // SAFETY: C lends an exclusive table and the owning arena.
        unsafe {
            let capacity = (self.capacity * 2).max(initial);
            let items: *mut T = cbm_arena_alloc(
                arena,
                capacity as usize * std::mem::size_of::<T>(),
            )
            .cast();
            if items.is_null() {
                return false;
            }
            if self.count > 0 {
                ptr::copy_nonoverlapping(self.items, items, self.count as usize);
                ffi_output::written(items, self.count as usize);
            }
            self.items = items;
            self.capacity = capacity;
            true
        }
    }

    unsafe fn entries(&self) -> &[T] {
        if self.count == 0 {
            return &[];
        }
        // SAFETY: The table owns its initialized prefix while the arena is live.
        unsafe { std::slice::from_raw_parts(self.items, self.count as usize) }
    }

    unsafe fn push(&mut self, item: T) {
        // SAFETY: The caller reserved capacity for this row.
        unsafe {
            ffi_output::write(self.items.add(self.count as usize), item);
            self.count += 1;
            ffi_output::written(self, 1);
        }
    }
}

unsafe fn copy(arena: *mut Arena, name: Name) -> Name {
    if name.is_null() {
        return ptr::null();
    }
    // SAFETY: Names are borrowed native C strings with a live arena.
    unsafe {
        cbm_arena_strndup(
            arena.cast(),
            name,
            CStr::from_ptr(name).to_bytes().len(),
        )
    }
}

unsafe fn name_eq(left: Name, right: &CStr) -> bool {
    // SAFETY: The named registry entry is a live C string when present.
    !left.is_null() && unsafe { CStr::from_ptr(left) == right }
}

impl Rows<Lambda> {
    unsafe fn find(&self, name: &CStr) -> Option<usize> {
        // SAFETY: The caller lends initialized entries and name strings.
        unsafe {
            self.entries()
                .iter()
                .position(|entry| name_eq(entry.name, name))
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_register_lambda(
    lambdas: &mut Rows<Lambda>,
    arena: *mut Arena,
    name: Name,
    node: &RawNode,
) {
    if name.is_null() {
        return;
    }
    // SAFETY: The C file lends its editable registry, source tree, and arena.
    unsafe {
        if !lambdas.grow_if_full(arena, 8) {
            return;
        }
        if let Some(index) = lambdas.find(CStr::from_ptr(name)) {
            ffi_output::write(&raw mut (*lambdas.items.add(index)).node, *node);
            ffi_output::written(lambdas, 1);
            return;
        }
        lambdas.push(Lambda {
            name: copy(arena, name),
            node: *node,
            expanding: false,
        });
    }
}

#[repr(C)]
struct LambdaNative {
    enter_scope: unsafe extern "C" fn(Context) -> Scope,
    enter_caller: unsafe extern "C" fn(Context) -> Name,
    leave: unsafe extern "C" fn(Context, Scope, Name),
    bind: unsafe extern "C" fn(Context, Name, Type),
    walk: unsafe extern "C" fn(Context, *const RawNode),
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_expand_lambda(
    context: Context,
    arena: *mut Arena,
    lambdas: *mut Rows<Lambda>,
    name: Name,
    call: &RawNode,
    expression: &ExpressionNative,
    native: &LambdaNative,
) -> bool {
    if name.is_null() {
        return false;
    }
    // SAFETY: The native context owns the table and tree. Keep indices across callbacks,
    // which can grow and replace the table while evaluating arguments or the body.
    unsafe {
        let Some(index) = (*lambdas).find(CStr::from_ptr(name)) else {
            return false;
        };
        let entry = (*lambdas).items.add(index).read();
        if entry.expanding {
            return true;
        }
        let expression = Expression::new(context, arena, expression);
        let lambda = Node::from_root(&entry.node);
        let call = Node::from_root(call);
        let saved_scope = (native.enter_scope)(context);
        if let (Some(params), Some(args)) =
            (lambda.field(c"parameters"), call.field(c"arguments"))
        {
            for (param, arg) in
                params.named_children().zip(args.named_children())
            {
                let name = match param.kind().to_bytes() {
                    b"identifier" => Some(param),
                    b"default_parameter" | b"typed_parameter" => param
                        .field(c"name")
                        .filter(|node| node.kind().to_bytes() == b"identifier"),
                    _ => None,
                };
                if let Some(name) = name {
                    let name = expression.text(name);
                    if !name.is_null() {
                        let ty = expression.eval(Some(arg));
                        (native.bind)(context, name, ty);
                    }
                }
            }
        }
        let saved_caller = (native.enter_caller)(context);
        if let Some(body) = lambda.field(c"body") {
            ffi_output::write(
                &raw mut (*(*lambdas).items.add(index)).expanding,
                true,
            );
            (native.walk)(context, body.as_raw());
            ffi_output::write(
                &raw mut (*(*lambdas).items.add(index)).expanding,
                false,
            );
        }
        (native.leave)(context, saved_scope, saved_caller);
        true
    }
}

fn literal_text(expression: &Expression<'_>, node: Node<'_>) -> Name {
    let literal = expression.text(node);
    if literal.is_null() {
        return ptr::null();
    }
    // SAFETY: Native node text is a terminated arena string.
    let bytes = unsafe { CStr::from_ptr(literal) }.to_bytes();
    if bytes.len() < 2
        || !matches!(bytes[0], b'"' | b'\'')
        || bytes.last() != bytes.first()
    {
        return literal;
    }
    // SAFETY: The source points inside the live arena spelling of this literal.
    unsafe {
        cbm_arena_strndup(
            expression.arena.cast(),
            literal.add(1),
            bytes.len() - 2,
        )
    }
}

#[repr(C)]
struct Symbol {
    qualified: Name,
    present: bool,
}

type LookupSymbol = unsafe extern "C" fn(Context, Name) -> Symbol;

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_register_dict_dispatch(
    context: Context,
    arena: *mut Arena,
    entries: &mut Rows<DictEntry>,
    expression: &ExpressionNative,
    variable: Name,
    dict: &RawNode,
    lookup: LookupSymbol,
) {
    if variable.is_null() || dict.is_null() {
        return;
    }
    let expression = Expression::new(context, arena, expression);
    // SAFETY: C lends its native registry and a live dictionary node.
    unsafe {
        for pair in Node::from_root(dict).named_children() {
            if pair.kind().to_bytes() != b"pair" {
                continue;
            }
            let (Some(key), Some(value)) =
                (pair.field(c"key"), pair.field(c"value"))
            else {
                continue;
            };
            if key.kind().to_bytes() != b"string"
                || value.kind().to_bytes() != b"identifier"
            {
                continue;
            }
            let key = literal_text(&expression, key);
            let value = expression.text(value);
            if key.is_null() || value.is_null() {
                continue;
            }
            let target = lookup(context, value);
            if !target.present {
                continue;
            }
            if !entries.grow_if_full(arena, 16) {
                return;
            }
            entries.push(DictEntry {
                variable: copy(arena, variable),
                key: copy(arena, key),
                target: copy(arena, target.qualified),
            });
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_lookup_dict_dispatch(
    context: Context,
    arena: *mut Arena,
    entries: &Rows<DictEntry>,
    expression: &ExpressionNative,
    variable: Name,
    key: &RawNode,
) -> Name {
    let expression = Expression::new(context, arena, expression);
    if key.is_null() {
        return ptr::null();
    }
    // SAFETY: C keeps the source tree and table data live for the lookup.
    unsafe {
        let key = literal_text(&expression, Node::from_root(key));
        if variable.is_null() || key.is_null() {
            return ptr::null();
        }
        let (variable, key) = (CStr::from_ptr(variable), CStr::from_ptr(key));
        entries
            .entries()
            .iter()
            .find(|entry| {
                name_eq(entry.variable, variable) && name_eq(entry.key, key)
            })
            .map_or(ptr::null(), |entry| entry.target)
    }
}
