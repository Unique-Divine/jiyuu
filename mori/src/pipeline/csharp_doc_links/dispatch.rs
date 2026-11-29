//! Route written crefs and documentation IDs through the C# resolver's lookup index.

mod path;

use super::{Reference, Segment};
use crate::{ffi_output, native_graph_buffer::Node};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

const NONE: c_int = -1;
const UNRESOLVED: c_int = 1;
const LOCAL: c_int = 2;
const MISSING: c_int = 0;
const AMBIGUOUS: c_int = 1;
const EXTERNAL: c_int = 2;
const TEST_ONLY: c_int = 3;
const GRAPH_GAP: c_int = 5;
const UNPARSEABLE: c_int = 6;

const PATH_TYPE: c_int = 0;
const PATH_NAMESPACE: c_int = 1;
const PATH_NAMESPACE_FAILURE: c_int = 3;
const PATH_RESULT: c_int = 4;
const MEMBER_INVISIBLE: c_int = 1;
const MEMBER_RESOLVED: c_int = 3;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Resolution {
    status: c_int,
    node: *const Node,
    exact: bool,
    reason: c_int,
    why: c_int,
}

impl Resolution {
    fn unresolved(reason: c_int) -> Self {
        Self {
            status: UNRESOLVED,
            reason,
            ..Self::default()
        }
    }

    fn ambiguous(why: c_int) -> Self {
        Self {
            why,
            ..Self::unresolved(AMBIGUOUS)
        }
    }

    fn nothing(self) -> bool {
        self.status == UNRESOLVED && matches!(self.reason, MISSING | EXTERNAL)
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Context {
    index: *const c_void,
    file_index: c_int,
    file: *const c_void,
    enclosing_type: c_int,
    member: c_int,
    region: c_int,
    unit: c_int,
    group: c_int,
    product: bool,
    global: bool,
    skip_region: c_int,
    passed_over: *mut bool,
    memo: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Path {
    status: c_int,
    entity: c_int,
    namespace: c_int,
    exact: bool,
    in_namespace: bool,
    next: *const Segment,
    joined: bool,
    resolution: Resolution,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Candidate {
    kind: u8,
    id: c_int,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Found {
    first: Candidate,
    count: c_int,
    invisible: bool,
    exact: bool,
    in_namespace: bool,
    joined: bool,
    why: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Where {
    type_segment: c_int,
    member_segment: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Use {
    reference: *const Reference,
    has_params: bool,
    position: Where,
    exact: bool,
    exact_type: bool,
}

#[repr(C)]
#[derive(Default)]
struct Query {
    name: *const c_char,
    arity: c_int,
    types_only: bool,
    statics: bool,
    constructors: bool,
    kind: u8,
}

impl Query {
    fn new(segment: &Segment, kind: u8) -> Self {
        Self {
            name: segment.name.as_ptr().cast(),
            arity: segment.arity,
            kind,
            ..Self::default()
        }
    }
}

#[repr(C)]
struct DeclaredType {
    name: *const c_char,
    entity: c_int,
    outer: c_int,
}

#[repr(C)]
struct EntityName {
    name: *const c_char,
    arity: c_int,
}

#[repr(C)]
struct Lookup {
    path: unsafe extern "C" fn(
        *const Context,
        *const Segment,
        c_int,
        bool,
    ) -> Path,
    path_unfound:
        unsafe extern "C" fn(*const Context, *const Path) -> Resolution,
    add_types: unsafe extern "C" fn(
        *const Context,
        bool,
        c_int,
        *const c_char,
        c_int,
        *mut Found,
    ),
    namespace_in_view: unsafe extern "C" fn(
        *const Context,
        c_int,
        *const c_char,
        usize,
    ) -> c_int,
    namespace_result: unsafe extern "C" fn() -> Resolution,
    namespace_unfound: unsafe extern "C" fn(*const Context, c_int) -> Resolution,
    type_result: unsafe extern "C" fn(*const Context, c_int, bool) -> Resolution,
    constructor:
        unsafe extern "C" fn(*const Context, c_int, *const Use) -> Resolution,
    static_constructor:
        unsafe extern "C" fn(*const Context, c_int, bool) -> Resolution,
    declarations: unsafe extern "C" fn(*const Context, c_int) -> DeclaredType,
    entity_name: unsafe extern "C" fn(*const Context, c_int) -> EntityName,
    lookup: unsafe extern "C" fn(
        *const Context,
        *const Query,
        *mut Found,
        *mut bool,
    ),
    level_entity:
        unsafe extern "C" fn(*const Context, c_int, *const Query, *mut Found),
    members_result: unsafe extern "C" fn(
        *const Context,
        c_int,
        *const Query,
        *const Use,
        *mut Resolution,
    ) -> c_int,
    accessor: unsafe extern "C" fn(
        *const Context,
        c_int,
        *const Segment,
        bool,
        *mut Resolution,
    ) -> bool,
    special: unsafe extern "C" fn(*const Context, c_int, *const c_char) -> bool,
    stub: unsafe extern "C" fn(
        *const Context,
        c_int,
        *const Query,
        *const Use,
        *mut Resolution,
    ) -> bool,
    inherited: unsafe extern "C" fn(
        *const Context,
        c_int,
        *const Segment,
        *const Use,
        u8,
        *mut Resolution,
    ) -> bool,
    member_unfound: unsafe extern "C" fn(
        *const Context,
        c_int,
        *const c_char,
        c_int,
    ) -> Resolution,
    simple_unfound: unsafe extern "C" fn(*const Context) -> Resolution,
    known_type_name: unsafe extern "C" fn(*const Context, *const c_char) -> bool,
}

// The callbacks borrow initialized values for the duration of the call.
fn borrowed<T>(value: &T) -> *const T {
    unsafe { ffi_output::written(value, 1) };
    value
}

impl Lookup {
    fn try_accessor(
        &self,
        context: &Context,
        entity: c_int,
        segment: &Segment,
        exact: bool,
    ) -> Option<Resolution> {
        let mut result = Resolution::unresolved(MISSING);
        unsafe { ffi_output::written(&raw const result, 1) };
        unsafe {
            (self.accessor)(context, entity, segment, exact, &raw mut result)
        }
        .then_some(result)
    }

    fn try_inherited(
        &self,
        context: &Context,
        entity: c_int,
        segment: &Segment,
        query: &Query,
        usage: &Use,
    ) -> Option<Resolution> {
        let mut result = Resolution::unresolved(MISSING);
        unsafe { ffi_output::written(&raw const result, 1) };
        let query_ptr = borrowed(query);
        let usage = borrowed(usage);
        let resolved = unsafe {
            (self.stub)(context, entity, query_ptr, usage, &raw mut result)
                || (self.inherited)(
                    context,
                    entity,
                    segment,
                    usage,
                    query.kind,
                    &raw mut result,
                )
        };
        resolved.then_some(result)
    }

    fn matched_member(
        &self,
        context: &Context,
        entity: c_int,
        query: &Query,
        usage: &Use,
    ) -> Option<Resolution> {
        let mut result = Resolution::unresolved(MISSING);
        unsafe { ffi_output::written(&raw const result, 1) };
        match unsafe {
            (self.members_result)(
                context,
                entity,
                borrowed(query),
                borrowed(usage),
                &raw mut result,
            )
        } {
            MEMBER_RESOLVED => Some(result),
            MEMBER_INVISIBLE => Some(Resolution::unresolved(TEST_ONLY)),
            _ => None,
        }
    }

    fn member(
        &self,
        context: &Context,
        entity: c_int,
        segment: &Segment,
        usage: &Use,
        kind: u8,
    ) -> Resolution {
        let query = Query::new(segment, kind);
        let name = unsafe { CStr::from_ptr(query.name) };
        let mut constructor = *usage;
        constructor.position.member_segment = NONE;
        if name == c"#ctor" {
            return unsafe {
                (self.constructor)(context, entity, borrowed(&constructor))
            };
        }
        if name == c"#cctor" {
            return unsafe {
                (self.static_constructor)(context, entity, usage.exact)
            };
        }

        let mut found = Found::default();
        unsafe {
            ffi_output::written(&raw const found, 1);
            (self.level_entity)(
                context,
                entity,
                borrowed(&query),
                &raw mut found,
            );
        }
        if found.count > 1 {
            return Resolution::ambiguous(found.why);
        }
        if found.count == 1 && found.first.kind == b'T' {
            let exact = usage.exact_type && !found.joined;
            if !usage.has_params {
                return unsafe {
                    (self.type_result)(context, found.first.id, exact)
                };
            }
            constructor.position.type_segment = usage.position.member_segment;
            constructor.exact = exact;
            return unsafe {
                (self.constructor)(
                    context,
                    found.first.id,
                    borrowed(&constructor),
                )
            };
        }
        if found.count == 1 {
            if let Some(result) =
                self.matched_member(context, entity, &query, usage)
            {
                return result;
            }
        } else {
            if found.invisible {
                return Resolution::unresolved(TEST_ONLY);
            }
            let entity_name = unsafe { (self.entity_name)(context, entity) };
            let own_name = kind == 0
                && segment.arity <= 0
                && name == unsafe { CStr::from_ptr(entity_name.name) };
            let on_type = context.enclosing_type >= 0
                && unsafe {
                    (self.declarations)(context, context.enclosing_type)
                }
                .entity
                    == entity;
            if own_name
                && (usage.has_params || entity_name.arity == 0 || !on_type)
            {
                return unsafe {
                    (self.constructor)(context, entity, borrowed(&constructor))
                };
            }
            if kind == 0
                && let Some(result) =
                    self.try_accessor(context, entity, segment, usage.exact)
            {
                return result;
            }
            // SAFETY: Use carries the original reference throughout the call.
            let indexer = unsafe { (*usage.reference).maybe_indexer };
            if indexer
                && matches!(kind, 0 | b'p')
                && unsafe {
                    (self.special)(context, entity, ffi_output::c_str(c"this"))
                }
            {
                return Resolution::unresolved(GRAPH_GAP);
            }
        }
        self.try_inherited(context, entity, segment, &query, usage)
            .unwrap_or_else(|| unsafe {
                (self.member_unfound)(context, entity, query.name, query.arity)
            })
    }

    fn simple_fallback(
        &self,
        context: &Context,
        reference: &Reference,
        usage: &Use,
    ) -> Resolution {
        let segment = &reference.segments[0];
        let query = Query::new(segment, 0);
        let mut local = context.enclosing_type;
        while local >= 0 {
            let ty = unsafe { (self.declarations)(context, local) };
            if local == context.enclosing_type
                && reference.has_params
                && segment.arity <= 0
                && unsafe {
                    CStr::from_ptr(ty.name) == CStr::from_ptr(query.name)
                }
            {
                let constructor = Use {
                    position: Where {
                        type_segment: NONE,
                        member_segment: NONE,
                    },
                    ..*usage
                };
                return unsafe {
                    (self.constructor)(
                        context,
                        ty.entity,
                        borrowed(&constructor),
                    )
                };
            }
            if let Some(result) =
                self.try_accessor(context, ty.entity, segment, usage.exact)
            {
                return result;
            }
            if reference.maybe_indexer
                && unsafe {
                    (self.special)(
                        context,
                        ty.entity,
                        ffi_output::c_str(c"this"),
                    )
                }
            {
                return Resolution::unresolved(GRAPH_GAP);
            }
            if let Some(result) =
                self.try_inherited(context, ty.entity, segment, &query, usage)
            {
                return result;
            }
            local = ty.outer;
        }
        unsafe { (self.simple_unfound)(context) }
    }

    fn simple(&self, context: &Context, reference: &Reference) -> Resolution {
        let segment = &reference.segments[0];
        let mut query = Query::new(segment, 0);
        let mut found = Found::default();
        let mut statics = false;
        unsafe {
            ffi_output::written(&raw const found, 1);
            ffi_output::written(&raw const statics, 1);
            (self.lookup)(
                context,
                borrowed(&query),
                &raw mut found,
                &raw mut statics,
            );
        }
        if found.count > 1 {
            return Resolution::ambiguous(found.why);
        }
        query.statics = statics;
        let exact = found.exact && !found.joined;
        let mut usage = Use {
            reference,
            has_params: reference.has_params,
            position: Where {
                type_segment: NONE,
                member_segment: 0,
            },
            exact,
            exact_type: false,
        };
        if found.count == 0 {
            return if found.invisible {
                Resolution::unresolved(TEST_ONLY)
            } else {
                self.simple_fallback(context, reference, &usage)
            };
        }
        let entity = found.first.id;
        match found.first.kind {
            b'L' | b'N' if reference.has_params => {
                Resolution::unresolved(MISSING)
            }
            b'L' => Resolution {
                status: LOCAL,
                ..Resolution::default()
            },
            b'N' => unsafe { (self.namespace_result)() },
            b'T' if !reference.has_params => unsafe {
                (self.type_result)(context, entity, exact)
            },
            b'T' if found.exact => Resolution::unresolved(MISSING),
            b'T' => {
                usage.position = Where {
                    type_segment: 0,
                    member_segment: NONE,
                };
                unsafe { (self.constructor)(context, entity, borrowed(&usage)) }
            }
            b'M' => self
                .matched_member(context, entity, &query, &usage)
                .or_else(|| {
                    self.try_inherited(context, entity, segment, &query, &usage)
                })
                .unwrap_or_else(|| unsafe {
                    (self.member_unfound)(
                        context,
                        entity,
                        query.name,
                        query.arity,
                    )
                }),
            _ => Resolution::unresolved(EXTERNAL),
        }
    }

    fn operator(&self, context: &Context, reference: &Reference) -> Resolution {
        let name = reference.operator_name.as_ptr().cast();
        if reference.segment_count > 0 {
            let path = unsafe {
                (self.path)(
                    context,
                    reference.segments.as_ptr(),
                    reference.segment_count,
                    true,
                )
            };
            return match path.status {
                PATH_NAMESPACE => unsafe {
                    (self.namespace_unfound)(context, path.namespace)
                },
                PATH_TYPE
                    if unsafe { (self.special)(context, path.entity, name) } =>
                {
                    Resolution::unresolved(GRAPH_GAP)
                }
                PATH_TYPE => unsafe {
                    (self.member_unfound)(context, path.entity, name, NONE)
                },
                _ => unsafe { (self.path_unfound)(context, borrowed(&path)) },
            };
        }
        let mut local = context.enclosing_type;
        while local >= 0 {
            let ty = unsafe { (self.declarations)(context, local) };
            if unsafe { (self.special)(context, ty.entity, name) } {
                return Resolution::unresolved(GRAPH_GAP);
            }
            local = ty.outer;
        }
        if context.enclosing_type < 0 {
            return Resolution::unresolved(MISSING);
        }
        let ty = unsafe { (self.declarations)(context, context.enclosing_type) };
        unsafe { (self.member_unfound)(context, ty.entity, name, NONE) }
    }

    fn qualified(
        &self,
        context: &Context,
        reference: &Reference,
        kind: u8,
        params: bool,
    ) -> Resolution {
        let count = reference.segment_count;
        let last = &reference.segments[(count - 1) as usize];
        let path = unsafe {
            (self.path)(context, reference.segments.as_ptr(), count - 1, true)
        };
        let mut usage = Use {
            reference,
            has_params: params,
            position: Where {
                type_segment: count - 2,
                member_segment: count - 1,
            },
            exact: path.exact,
            exact_type: path.exact || path.in_namespace,
        };
        if path.status == PATH_TYPE {
            return self.member(context, path.entity, last, &usage, kind);
        }
        if path.status != PATH_NAMESPACE {
            return unsafe { (self.path_unfound)(context, borrowed(&path)) };
        }

        let name = last.name.as_ptr().cast::<c_char>();
        let mut found = Found::default();
        let is_namespace = if kind == 0 {
            unsafe {
                ffi_output::written(&raw const found, 1);
                (self.add_types)(
                    context,
                    true,
                    path.namespace,
                    name,
                    last.arity.max(0),
                    &raw mut found,
                );
                last.arity <= 0
                    && (self.namespace_in_view)(
                        context,
                        path.namespace,
                        name,
                        CStr::from_ptr(name).to_bytes().len(),
                    ) >= 0
            }
        } else {
            false
        };
        if found.count + c_int::from(is_namespace) > 1 {
            return Resolution::ambiguous(found.why);
        }
        if is_namespace {
            return if params {
                Resolution::unresolved(MISSING)
            } else {
                unsafe { (self.namespace_result)() }
            };
        }
        if found.count == 0 {
            return if found.invisible {
                Resolution::unresolved(TEST_ONLY)
            } else {
                unsafe { (self.namespace_unfound)(context, path.namespace) }
            };
        }

        usage.exact_type &= !found.joined;
        if !params {
            return unsafe {
                (self.type_result)(context, found.first.id, usage.exact_type)
            };
        }
        usage.position = Where {
            type_segment: count - 1,
            member_segment: NONE,
        };
        usage.exact = usage.exact_type;
        unsafe { (self.constructor)(context, found.first.id, borrowed(&usage)) }
    }

    fn doc_id(&self, context: &Context, reference: &Reference) -> Resolution {
        let absolute = Context {
            enclosing_type: NONE,
            member: NONE,
            ..*context
        };
        borrowed(&absolute);
        if matches!(reference.doc_id, b'T' | b'N') {
            let path = unsafe {
                (self.path)(
                    &absolute,
                    reference.segments.as_ptr(),
                    reference.segment_count,
                    false,
                )
            };
            if path.status == PATH_RESULT {
                return path.resolution;
            }
            if reference.doc_id == b'N' {
                return match path.status {
                    PATH_NAMESPACE => unsafe { (self.namespace_result)() },
                    PATH_NAMESPACE_FAILURE => Resolution::unresolved(EXTERNAL),
                    _ => Resolution::unresolved(MISSING),
                };
            }
            return match path.status {
                PATH_TYPE => unsafe {
                    (self.type_result)(&absolute, path.entity, !path.joined)
                },
                PATH_NAMESPACE => Resolution::unresolved(MISSING),
                _ => unsafe { (self.path_unfound)(&absolute, borrowed(&path)) },
            };
        }
        if reference.segment_count < 2 {
            return Resolution::unresolved(UNPARSEABLE);
        }
        let (kind, params) = match reference.doc_id {
            b'M' => (b'c', true),
            b'O' => (b'c', false),
            b'P' => (b'p', reference.has_params),
            b'E' => (b'e', false),
            _ => (b'v', false),
        };
        self.qualified(&absolute, reference, kind, params)
    }

    fn form(&self, context: &Context, reference: &Reference) -> Resolution {
        if reference.operator {
            self.operator(context, reference)
        } else if reference.doc_id != 0 {
            self.doc_id(context, reference)
        } else if reference.segment_count == 1 && !context.global {
            self.simple(context, reference)
        } else {
            self.qualified(context, reference, 0, reference.has_params)
        }
    }

    fn resolve(&self, context: &Context, reference: &Reference) -> Resolution {
        let mut passed_over = false;
        let visible = Context {
            passed_over: &raw mut passed_over,
            ..*context
        };
        unsafe { ffi_output::written(&raw const passed_over, 1) };
        borrowed(&visible);
        let result = self.form(&visible, reference);
        if !passed_over || !result.nothing() {
            return result;
        }
        // A namespace that only test code declares may have been skipped.
        let as_test = Context {
            product: false,
            passed_over: ptr::null_mut(),
            ..*context
        };
        borrowed(&as_test);
        let test_result = self.form(&as_test, reference);
        if test_result.nothing()
            || (test_result.status == UNRESOLVED
                && test_result.reason == UNPARSEABLE)
        {
            result
        } else {
            Resolution::unresolved(TEST_ONLY)
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_resolve_form(
    lookup: *const Lookup,
    context: *const Context,
    reference: *const Reference,
    out: *mut Resolution,
) {
    // SAFETY: These pointers come from the C resolver and live through lookup.
    let result = unsafe { (&*lookup).resolve(&*context, &*reference) };
    unsafe { ffi_output::write(out, result) };
}
