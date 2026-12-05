//! Conditional types and `infer` bindings used by the TypeScript resolver.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::size_of;
use std::ptr::null;
use std::slice;

use crate::go_eval::native::{Type, cbm_type_named};
use crate::native_type_registry::{
    Arena, RegisteredType, TypeRegistry, cbm_arena_alloc,
    cbm_registry_lookup_type,
};
use crate::ts_relater::{
    FUNC, INFER, NAMED, Shape, TEMPLATE, TUPLE, TYPE_PARAM, UNION, ViewType,
    terminated,
};
use crate::ts_type_text::ffi::{
    cbm_type_conditional, cbm_type_template, cbm_type_tuple, cbm_type_union,
    mark_written,
};

const MAX_DEPTH: c_int = 16;
const MAX_DETECT_DEPTH: c_int = 32;
const MAX_BINDINGS: usize = 8;

#[repr(C)]
struct Conditional {
    check: Type,
    extends: Type,
    yes: Type,
    no: Type,
}

type ReadConditional = unsafe extern "C" fn(Type) -> Conditional;
type Assignable = unsafe extern "C" fn(*mut c_void, Type, Type) -> bool;

#[derive(Clone, Copy)]
struct Binding {
    name: *const c_char,
    ty: Type,
}

struct Bindings {
    entries: [Binding; MAX_BINDINGS],
    len: usize,
}

impl Bindings {
    fn get(&self, name: &[u8]) -> Option<Type> {
        self.entries[..self.len]
            .iter()
            // SAFETY: Active entries hold a NUL-terminated name from the pattern.
            .find(|entry| {
                unsafe { CStr::from_ptr(entry.name) }.to_bytes() == name
            })
            .map(|entry| entry.ty)
    }
}

struct Context {
    arena: *mut Arena,
    native: *mut c_void,
    read_type: ViewType,
    read_conditional: ReadConditional,
    assignable: Assignable,
}

impl Context {
    fn view(&self, ty: Type) -> Shape {
        // SAFETY: The resolver supplies a live type view or accepts null.
        unsafe { (self.read_type)(ty) }
    }

    fn assignable(&self, left: Type, right: Type) -> bool {
        // SAFETY: The context and type pointers belong to the live resolver.
        unsafe { (self.assignable)(self.native, left, right) }
    }

    fn map_types(
        &self,
        values: &[Type],
        mut map: impl FnMut(Type) -> Type,
    ) -> Option<*const Type> {
        let count = values.len() + 1;
        let bytes = count.checked_mul(size_of::<Type>())?;
        // SAFETY: The caller lends the resolver's live arena.
        let result =
            unsafe { cbm_arena_alloc(self.arena, bytes).cast::<Type>() };
        if result.is_null() {
            return None;
        }
        for (index, &ty) in values.iter().enumerate() {
            // SAFETY: Each write stays within the new arena allocation.
            unsafe { result.add(index).write(map(ty)) };
        }
        // SAFETY: The initialized list ends with a null type for the C constructor.
        unsafe {
            result.add(values.len()).write(null());
            mark_written(slice::from_raw_parts(result, count));
        }
        Some(result)
    }

    fn contains_infer(&self, ty: Type, depth: c_int) -> bool {
        if ty.is_null() || depth > MAX_DETECT_DEPTH {
            return false;
        }
        let shape = self.view(ty);
        match shape.kind {
            INFER => true,
            TEMPLATE | TUPLE if !shape.children.is_null() => shape
                .children()
                .iter()
                .any(|&child| self.contains_infer(child, depth + 1)),
            FUNC => {
                // SAFETY: Both signature lists are null or terminated in the live arena.
                unsafe {
                    terminated(shape.returns)
                        .chain(terminated(shape.children))
                        .any(|child| self.contains_infer(child, depth + 1))
                }
            }
            _ => false,
        }
    }

    fn match_with_infer(
        &self,
        source: Type,
        pattern: Type,
        binds: &mut Bindings,
        depth: c_int,
    ) -> bool {
        if depth > MAX_DEPTH || source.is_null() || pattern.is_null() {
            return false;
        }
        let pattern_shape = self.view(pattern);
        if pattern_shape.kind == INFER {
            if binds.len >= MAX_BINDINGS {
                return false;
            }
            let Some(name) = pattern_shape.name() else {
                return false;
            };
            if let Some(existing) = binds.get(name.to_bytes()) {
                return self.assignable(source, existing)
                    && self.assignable(existing, source);
            }
            binds.entries[binds.len] = Binding {
                name: name.as_ptr(),
                ty: source,
            };
            binds.len += 1;
            return true;
        }

        let source_shape = self.view(source);
        if source_shape.kind != pattern_shape.kind {
            return self.assignable(source, pattern);
        }
        match pattern_shape.kind {
            TEMPLATE | TUPLE => {
                if pattern_shape.kind == TEMPLATE
                    && !source_shape
                        .name()
                        .zip(pattern_shape.name())
                        .is_some_and(|(a, b)| a == b)
                {
                    return false;
                }
                source_shape.count == pattern_shape.count
                    && source_shape
                        .children()
                        .iter()
                        .zip(pattern_shape.children())
                        .all(|(&a, &b)| {
                            self.match_with_infer(a, b, binds, depth + 1)
                        })
            }
            FUNC => {
                let (source_return, pattern_return) =
                    (source_shape.first_return(), pattern_shape.first_return());
                if !source_return.is_null()
                    && !pattern_return.is_null()
                    && !self.match_with_infer(
                        source_return,
                        pattern_return,
                        binds,
                        depth + 1,
                    )
                {
                    return false;
                }
                // SAFETY: The parameter arrays are null or terminated in the live arena.
                unsafe {
                    let source_count = terminated(source_shape.children).count();
                    let pattern_count =
                        terminated(pattern_shape.children).count();
                    if source_count != pattern_count {
                        return source_count >= pattern_count;
                    }
                    terminated(source_shape.children)
                        .zip(terminated(pattern_shape.children))
                        .all(|(a, b)| {
                            self.match_with_infer(a, b, binds, depth + 1)
                        })
                }
            }
            _ => self.assignable(source, pattern),
        }
    }

    fn substitute(&self, ty: Type, binds: &Bindings, depth: c_int) -> Type {
        if ty.is_null() || depth > MAX_DEPTH || binds.len == 0 {
            return ty;
        }
        let shape = self.view(ty);
        match shape.kind {
            NAMED | TYPE_PARAM => {
                let Some(name) = shape.name() else { return ty };
                let bytes = name.to_bytes();
                let short_name = if shape.kind == NAMED {
                    bytes.rsplit(|&b| b == b'.').next().unwrap_or(bytes)
                } else {
                    bytes
                };
                binds.get(short_name).unwrap_or(ty)
            }
            TEMPLATE | TUPLE if shape.count > 0 && !shape.children.is_null() => {
                let Some(children) = self.map_types(shape.children(), |child| {
                    self.substitute(child, binds, depth + 1)
                }) else {
                    return ty;
                };
                // SAFETY: Both constructors copy the initialized arena list.
                unsafe {
                    if shape.kind == TEMPLATE {
                        cbm_type_template(
                            self.arena.cast(),
                            shape.name,
                            children,
                            shape.count,
                        )
                    } else {
                        cbm_type_tuple(self.arena.cast(), children, shape.count)
                    }
                }
            }
            _ => ty,
        }
    }

    fn evaluate(&self, ty: Type, depth: c_int) -> Type {
        if ty.is_null() || depth > MAX_DEPTH {
            return ty;
        }
        // SAFETY: The adapter reads the live native type if it is conditional.
        let conditional = unsafe { (self.read_conditional)(ty) };
        if conditional.check.is_null() || conditional.extends.is_null() {
            return ty;
        }
        let check = self.view(conditional.check);
        if check.kind == UNION && check.count > 0 && !check.children.is_null() {
            let Some(results) = self.map_types(check.children(), |member| {
                // SAFETY: Each branch points to an existing type in the arena.
                let sub = unsafe {
                    cbm_type_conditional(
                        self.arena.cast(),
                        member,
                        conditional.extends,
                        conditional.yes,
                        conditional.no,
                    )
                };
                self.evaluate(sub, depth + 1)
            }) else {
                return ty;
            };
            // SAFETY: The result list has check.count initialized entries.
            return unsafe {
                if check.count == 1 {
                    *results
                } else {
                    cbm_type_union(self.arena.cast(), results, check.count)
                }
            };
        }
        if self.contains_infer(conditional.extends, 0) {
            let mut binds = Bindings {
                entries: [Binding {
                    name: null(),
                    ty: null(),
                }; MAX_BINDINGS],
                len: 0,
            };
            if self.match_with_infer(
                conditional.check,
                conditional.extends,
                &mut binds,
                0,
            ) {
                return self.substitute(conditional.yes, &binds, 0);
            }
            return conditional.no;
        }
        if self.assignable(conditional.check, conditional.extends) {
            conditional.yes
        } else {
            conditional.no
        }
    }
}

/// # Safety
/// The caller lends the resolver context, arena, callbacks, and type for the
/// entire evaluation. A returned type belongs to the caller's arena.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_eval_conditional(
    arena: *mut Arena,
    native: *mut c_void,
    ty: Type,
    depth: c_int,
    read_type: ViewType,
    read_conditional: ReadConditional,
    assignable: Assignable,
) -> Type {
    Context {
        arena,
        native,
        read_type,
        read_conditional,
        assignable,
    }
    .evaluate(ty, depth)
}

pub(crate) const ALIAS: u32 = 15;
const CONDITIONAL: u32 = 26;
const MAX_REGISTRY_ALIASES: usize = 16;

type EvaluateConditional =
    unsafe extern "C" fn(*mut c_void, Type, c_int) -> Type;
type ReadAlias = unsafe extern "C" fn(*const RegisteredType) -> *const c_char;

unsafe extern "C" {
    pub(crate) fn cbm_type_resolve_alias(ty: Type) -> Type;
}

/// # Safety
/// The caller lends a live arena, type, registry and conditional resolver.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_simplify_type(
    context: *mut c_void,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    mut ty: Type,
    view_type: ViewType,
    evaluate: EvaluateConditional,
    read_alias: ReadAlias,
) -> Type {
    if ty.is_null() || registry.is_null() {
        return ty;
    }
    // SAFETY: Each type and its view borrow the live resolver's arena or registry.
    unsafe {
        let mut shape = view_type(ty);
        while shape.kind == CONDITIONAL {
            let evaluated = evaluate(context, ty, 0);
            if evaluated.is_null() || evaluated == ty {
                return ty;
            }
            ty = evaluated;
            shape = view_type(ty);
        }
        // Native aliases and named registry aliases have different resolution rules.
        if shape.kind == ALIAS {
            return cbm_type_resolve_alias(ty);
        }
        for _ in 0..MAX_REGISTRY_ALIASES {
            if shape.kind != NAMED {
                break;
            }
            let row = cbm_registry_lookup_type(registry, shape.name);
            if row.is_null() {
                break;
            }
            let alias = read_alias(row);
            if alias.is_null() {
                break;
            }
            ty = cbm_type_named(arena.cast(), alias);
            shape = view_type(ty);
        }
    }
    ty
}
