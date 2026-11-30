//! Member, method, and indexed access resolution for TypeScript receiver types.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::size_of;
use std::ptr::{null, null_mut};

use crate::go_eval::native::{Type, cbm_type_named, cbm_type_unknown};
use crate::native_type_registry::{
    Arena, RegisteredFunc, RegisteredType, TypeRegistry, cbm_arena_alloc,
    cbm_registry_lookup_func, cbm_registry_lookup_type,
};
use crate::ts_relater::{
    FUNC, NAMED, Shape, TEMPLATE, UNION, ViewType, terminated,
};
use crate::ts_type_text::ffi::{cbm_type_union, mark_written};

const BUILTIN: u32 = 9;
const INTERSECTION: u32 = 21;
const LITERAL: u32 = 22;
const OBJECT: u32 = 27;
const MAX_DEPTH: c_int = 64;
const INLINE_CAPACITY: usize = 16;

type Names = *const *const c_char;
type Types = *const Type;

unsafe extern "C" {
    fn cbm_registry_resolve_alias(
        registry: *const TypeRegistry,
        name: *const c_char,
    ) -> *const RegisteredType;
    pub(super) fn cbm_registry_lookup_method_aliased(
        registry: *const TypeRegistry,
        owner: *const c_char,
        name: *const c_char,
    ) -> *const RegisteredFunc;
    pub(crate) fn cbm_type_substitute(
        arena: *mut Arena,
        ty: Type,
        params: Names,
        args: Types,
    ) -> Type;
    fn cbm_type_ts_literal(
        arena: *mut Arena,
        tag: *const c_char,
        value: *const c_char,
    ) -> Type;
    fn cbm_type_is_unknown(ty: Type) -> bool;
}

#[repr(C)]
pub(crate) struct Fields {
    pub(crate) names: Names,
    pub(crate) types: Types,
}

#[repr(C)]
struct RegisteredMembers {
    fields: Fields,
    method_names: Names,
    method_qns: Names,
    parents: Names,
    parameters: Names,
}

type Simplify = unsafe extern "C" fn(*mut c_void, Type) -> Type;
type Wrapper = unsafe extern "C" fn(*const c_char) -> *const c_char;
type RegistryView =
    unsafe extern "C" fn(*const RegisteredType) -> RegisteredMembers;
type ObjectView = unsafe extern "C" fn(Type) -> Fields;
type Signature = unsafe extern "C" fn(*const RegisteredFunc) -> Type;
type Debug = unsafe extern "C" fn(c_int, *const c_char, *const c_char);
type AllocationFailure = unsafe extern "C" fn();

#[repr(C)]
struct Context {
    native: *mut c_void,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    read_type: ViewType,
    simplify: Simplify,
    wrapper: Wrapper,
    read_registered: RegistryView,
    read_object: ObjectView,
    signature: Signature,
    debug: Option<Debug>,
    allocation_failure: AllocationFailure,
}

/// The caller lends both parallel native lists and the requested name.
pub(crate) unsafe fn matching_rows<T>(
    names: Names,
    values: *const *const T,
    name: &CStr,
) -> impl Iterator<Item = *const T> {
    // SAFETY: The caller lends a terminated list and a value per name.
    unsafe {
        terminated(names)
            .enumerate()
            .filter_map(move |(index, candidate)| {
                if values.is_null() || CStr::from_ptr(candidate) != name {
                    None
                } else {
                    Some(*values.add(index))
                }
            })
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Visit {
    name: *const c_char,
    depth: c_int,
}

struct Visits {
    inline: [Visit; INLINE_CAPACITY],
    heap: *mut Visit,
    count: usize,
    capacity: usize,
    steps: c_int,
}

impl Visits {
    fn new() -> Self {
        Self {
            inline: [Visit {
                name: null(),
                depth: 0,
            }; INLINE_CAPACITY],
            heap: null_mut(),
            count: 0,
            capacity: INLINE_CAPACITY,
            steps: 0,
        }
    }

    fn entries(&mut self) -> *mut Visit {
        if self.heap.is_null() {
            self.inline.as_mut_ptr()
        } else {
            self.heap
        }
    }

    fn admit(&mut self, ctx: &Context, name: &CStr, depth: c_int) -> bool {
        let old = self.entries();
        for i in 0..self.count {
            // SAFETY: Every row below count has a live arena name.
            let entry = unsafe { &mut *old.add(i) };
            if unsafe { CStr::from_ptr(entry.name) } == name {
                if entry.depth <= depth {
                    return false;
                }
                entry.depth = depth;
                return true;
            }
        }
        if self.count == self.capacity {
            let capacity = self.capacity * 2;
            // SAFETY: The caller lends a live arena, and the allocation holds capacity rows.
            let larger = unsafe {
                cbm_arena_alloc(ctx.arena, capacity * size_of::<Visit>())
                    .cast::<Visit>()
            };
            if larger.is_null() {
                // SAFETY: The caller supplies its existing allocation-error reporter.
                unsafe { (ctx.allocation_failure)() };
                return false;
            }
            // SAFETY: Both arrays hold count entries and the allocations do not overlap.
            unsafe { old.copy_to_nonoverlapping(larger, self.count) };
            self.heap = larger;
            self.capacity = capacity;
        }
        // SAFETY: One slot is available beyond the initialized prefix.
        unsafe {
            self.entries().add(self.count).write(Visit {
                name: name.as_ptr(),
                depth,
            })
        };
        self.count += 1;
        true
    }
}

fn unknown() -> Type {
    // SAFETY: The unknown singleton is static.
    unsafe { cbm_type_unknown() }
}

fn unwrap_template(ty: Type, view: ViewType) -> Type {
    if ty.is_null() {
        return ty;
    }
    // SAFETY: The caller lends a live type view and its children.
    let ty_view = unsafe { view(ty) };
    if ty_view.kind != TEMPLATE
        || ty_view.count < 1
        || ty_view.children.is_null()
    {
        return ty;
    }
    let Some(name) = ty_view.name() else {
        return ty;
    };
    let arg = ty_view.children()[0];
    match name.to_bytes() {
        b"Partial" | b"Required" | b"Readonly" | b"NonNullable" | b"Pick"
        | b"Omit" | b"Awaited" | b"Exclude" | b"Extract" => arg,
        b"ReturnType" if !arg.is_null() => {
            // SAFETY: The first argument borrows the same live arena.
            let arg = unsafe { view(arg) };
            if arg.kind == FUNC {
                let returns = arg.first_return();
                if !returns.is_null() {
                    return returns;
                }
            }
            ty
        }
        _ => ty,
    }
}

impl Context {
    fn view(&self, ty: Type) -> Shape {
        // SAFETY: The caller supplies an adapter over its live types.
        unsafe { (self.read_type)(ty) }
    }

    fn base(&self, recv: Type) -> Type {
        // SAFETY: The caller lends its context and receiver for simplification.
        unwrap_template(
            unsafe { (self.simplify)(self.native, recv) },
            self.read_type,
        )
    }

    fn named(&self, name: *const c_char) -> Type {
        // SAFETY: The native constructor copies a live name into the file arena.
        unsafe { cbm_type_named(self.arena.cast(), name) }
    }

    fn registered(
        &self,
        name: *const c_char,
        aliases: bool,
    ) -> Option<RegisteredMembers> {
        // SAFETY: The registry and names stay live throughout resolution.
        unsafe {
            let mut row = null();
            if aliases {
                row = cbm_registry_resolve_alias(self.registry, name);
            }
            if row.is_null() {
                row = cbm_registry_lookup_type(self.registry, name);
            }
            (!row.is_null()).then(|| (self.read_registered)(row))
        }
    }

    fn function(&self, qn: *const c_char) -> *const RegisteredFunc {
        // SAFETY: The registry lends its function row for the duration of the walk.
        unsafe { cbm_registry_lookup_func(self.registry, qn) }
    }

    fn signature(&self, func: *const RegisteredFunc) -> Type {
        // SAFETY: The adapter accepts a live function or null.
        unsafe { (self.signature)(func) }
    }

    fn member(
        &self,
        recv: Type,
        name: &CStr,
        depth: c_int,
        visits: &mut Visits,
    ) -> Type {
        visits.steps += 1;
        if recv.is_null() || depth >= MAX_DEPTH {
            return unknown();
        }
        let base = self.base(recv);
        if base.is_null() {
            return unknown();
        }
        let ty = self.view(base);
        match ty.kind {
            BUILTIN => {
                // SAFETY: The wrapper lookup borrows an optional builtin name.
                let wrapper = unsafe { (self.wrapper)(ty.name) };
                if wrapper.is_null() {
                    return unknown();
                }
                self.member(self.named(wrapper), name, depth + 1, visits)
            }
            TEMPLATE => {
                let Some(row) = self.registered(ty.name, false) else {
                    return unknown();
                };
                // SAFETY: The views lend valid registered property and method lists.
                unsafe {
                    if let Some(field) =
                        matching_rows(row.fields.names, row.fields.types, name)
                            .next()
                    {
                        return cbm_type_substitute(
                            self.arena,
                            field,
                            row.parameters,
                            ty.children,
                        );
                    }
                    for qn in
                        matching_rows(row.method_names, row.method_qns, name)
                    {
                        let sig = self.signature(self.function(qn));
                        if !sig.is_null() {
                            return cbm_type_substitute(
                                self.arena,
                                sig,
                                row.parameters,
                                ty.children,
                            );
                        }
                    }
                }
                unknown()
            }
            OBJECT => {
                // SAFETY: The object view borrows the property arrays from the live type.
                unsafe {
                    let fields = (self.read_object)(base);
                    matching_rows(fields.names, fields.types, name)
                        .next()
                        .unwrap_or_else(unknown)
                }
            }
            UNION | INTERSECTION
                if depth + 1 < MAX_DEPTH && !ty.children.is_null() =>
            {
                for &child in ty.children() {
                    let ty = self.member(child, name, depth + 1, visits);
                    if !unsafe { cbm_type_is_unknown(ty) } {
                        return ty;
                    }
                }
                unknown()
            }
            NAMED => {
                let Some(qn) = ty.name() else {
                    return unknown();
                };
                if !visits.admit(self, qn, depth) {
                    return unknown();
                }
                let Some(row) = self.registered(qn.as_ptr(), true) else {
                    return unknown();
                };
                // SAFETY: The registry lends the field, method, and parent lists.
                unsafe {
                    if let Some(field) =
                        matching_rows(row.fields.names, row.fields.types, name)
                            .next()
                    {
                        return field;
                    }
                    if let Some(method) =
                        matching_rows(row.method_names, row.method_qns, name)
                            .next()
                    {
                        let sig = self.signature(self.function(method));
                        return if sig.is_null() { unknown() } else { sig };
                    }
                    if depth + 1 < MAX_DEPTH {
                        for parent in terminated(row.parents) {
                            let ty = self.member(
                                self.named(parent),
                                name,
                                depth + 1,
                                visits,
                            );
                            if !cbm_type_is_unknown(ty) {
                                return ty;
                            }
                        }
                    }
                }
                unknown()
            }
            _ => unknown(),
        }
    }

    fn method(
        &self,
        recv: Type,
        name: &CStr,
        depth: c_int,
        visits: &mut Visits,
    ) -> *const RegisteredFunc {
        visits.steps += 1;
        if recv.is_null() || depth >= MAX_DEPTH {
            return null();
        }
        let base = self.base(recv);
        if base.is_null() {
            return null();
        }
        let ty = self.view(base);
        if ty.kind == BUILTIN {
            // SAFETY: The native wrapper table borrows an optional built-in name.
            let wrapper = unsafe { (self.wrapper)(ty.name) };
            return if wrapper.is_null() {
                null()
            } else {
                self.method(self.named(wrapper), name, depth + 1, visits)
            };
        }
        if let Some(debug) = self.debug {
            let qn = if matches!(ty.kind, NAMED | TEMPLATE) {
                ty.name
            } else {
                c"<other>".as_ptr()
            };
            // SAFETY: The reporter borrows the current kind and names for this call.
            unsafe { debug(ty.kind as c_int, qn, name.as_ptr()) };
        }
        match ty.kind {
            TEMPLATE => {
                let Some(row) = self.registered(ty.name, false) else {
                    return null();
                };
                // SAFETY: The native registry lends two parallel method lists.
                unsafe { matching_rows(row.method_names, row.method_qns, name) }
                    .next()
                    .map_or(null(), |qn| self.function(qn))
            }
            UNION | INTERSECTION
                if depth + 1 < MAX_DEPTH && !ty.children.is_null() =>
            {
                for &child in ty.children() {
                    let method = self.method(child, name, depth + 1, visits);
                    if !method.is_null() {
                        return method;
                    }
                }
                null()
            }
            NAMED => {
                let Some(qn) = ty.name() else { return null() };
                if !visits.admit(self, qn, depth) {
                    return null();
                }
                // SAFETY: The native registry lends a direct method row when present.
                let method = unsafe {
                    cbm_registry_lookup_method_aliased(
                        self.registry,
                        qn.as_ptr(),
                        name.as_ptr(),
                    )
                };
                if !method.is_null() {
                    return method;
                }
                if let Some(row) = self.registered(qn.as_ptr(), false)
                    && depth + 1 < MAX_DEPTH
                {
                    // SAFETY: The registered type lends the ordered list of parents.
                    for parent in unsafe { terminated(row.parents) } {
                        let method = self.method(
                            self.named(parent),
                            name,
                            depth + 1,
                            visits,
                        );
                        if !method.is_null() {
                            return method;
                        }
                    }
                }
                null()
            }
            _ => null(),
        }
    }
}

/// # Safety
/// C lends its context, receiver, name, and writable step counter for the walk.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_lookup_member(
    ctx: &Context,
    recv: Type,
    name: *const c_char,
    steps: &mut c_int,
) -> Type {
    if name.is_null() {
        *steps = 1;
        return unknown();
    }
    let mut visits = Visits::new();
    // SAFETY: The caller lends a NUL-terminated member name.
    let result =
        ctx.member(recv, unsafe { CStr::from_ptr(name) }, 0, &mut visits);
    *steps = visits.steps;
    result
}

/// # Safety
/// C lends its context, receiver, name, and writable step counter for the walk.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_lookup_method(
    ctx: &Context,
    recv: Type,
    name: *const c_char,
    steps: &mut c_int,
) -> *const RegisteredFunc {
    if name.is_null() {
        *steps = 1;
        return null();
    }
    let mut visits = Visits::new();
    // SAFETY: The caller lends a NUL-terminated method name.
    let result =
        ctx.method(recv, unsafe { CStr::from_ptr(name) }, 0, &mut visits);
    *steps = visits.steps;
    result
}

/// # Safety
/// The type and view callback borrow the live file or registry for the call.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_unwrap_passthrough_template(
    ty: Type,
    view: ViewType,
) -> Type {
    unwrap_template(ty, view)
}

/// # Safety
/// C lends the live context and operand to its native type adapters.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_eval_keyof(
    ctx: &Context,
    operand: Type,
) -> Type {
    if operand.is_null() {
        return unknown();
    }
    let ty = ctx.view(unsafe { (ctx.simplify)(ctx.native, operand) });
    if ty.kind != NAMED {
        return unknown();
    }
    let Some(row) = ctx.registered(ty.name, false) else {
        return unknown();
    };
    let mut keys = [null(); 64];
    let mut count = 0;
    // SAFETY: The registry lends a terminated field list and the arena outlives the result.
    for name in unsafe { terminated(row.fields.names) }.take(63) {
        keys[count] =
            unsafe { cbm_type_ts_literal(ctx.arena, c"string".as_ptr(), name) };
        count += 1;
    }
    match count {
        0 => unknown(),
        1 => keys[0],
        _ => {
            mark_written(&keys[..=count]);
            // SAFETY: The constructor copies the counted keys from the initialized array.
            unsafe {
                cbm_type_union(ctx.arena.cast(), keys.as_ptr(), count as c_int)
            }
        }
    }
}

/// # Safety
/// C lends the live context, object, key, and step counter for this call.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_eval_indexed_access(
    ctx: &Context,
    object: Type,
    key: Type,
    steps: &mut c_int,
) -> Type {
    if object.is_null() || key.is_null() {
        return unknown();
    }
    let key = ctx.view(key);
    if key.kind == LITERAL
        && key.name().is_some_and(|tag| tag == c"string")
        && let Some(value) = key.value()
    {
        // SAFETY: The string literal name borrows the live type arena.
        return unsafe {
            cbm_rust_ts_lookup_member(ctx, object, value.as_ptr(), steps)
        };
    }
    unknown()
}
