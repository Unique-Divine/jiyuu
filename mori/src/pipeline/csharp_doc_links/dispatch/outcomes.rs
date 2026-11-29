//! Resolve constructors, accessors, stubs, and unresolved C# documentation names.

use super::{
    Context, EXTERNAL, GRAPH_GAP, Lookup, MEMBER_INVISIBLE, MEMBER_RESOLVED,
    MISSING, NONE, PATH_NAMESPACE_FAILURE, PATH_RESULT, Path, Query, Resolution,
    Segment, TEST_ONLY, Use, Where, borrowed,
};
use crate::csharp_doc_links::{scope::files::File, units::Unit};
use crate::ffi_output;
use std::ffi::{CStr, c_char, c_int};
use std::ptr;

const OK: c_int = 0;
const NO_MEMBER: c_int = 0;
const SCOPE_AMBIGUITY: c_int = 0;

// A missing name can come from outside the repository when either scope is open.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_scope_open(
    context: *const Context,
    units: *const Unit,
) -> bool {
    // SAFETY: The lookup borrows the live unit, file, and region tables.
    let context = unsafe { &*context };
    if context.unit >= 0 && unsafe { (*units.add(context.unit as usize)).open } {
        return true;
    }
    let file = unsafe { &*context.file.cast::<File>() };
    unsafe { (*file.regions.add(context.region as usize)).open }
}

#[repr(C)]
pub(super) struct Entity {
    name: *const c_char,
    kind: u8,
    incomplete: bool,
    open: bool,
}

#[repr(C)]
pub(super) struct OutcomeApi {
    pub(super) entity: unsafe extern "C" fn(*const Context, c_int) -> Entity,
    pub(super) default_constructor:
        unsafe extern "C" fn(*const Context, c_int) -> bool,
    pub(super) missing_part: unsafe extern "C" fn(
        *const Context,
        c_int,
        *const c_char,
        c_int,
    ) -> c_int,
    pub(super) scope_open: unsafe extern "C" fn(*const Context) -> bool,
    pub(super) namespace_open:
        unsafe extern "C" fn(*const Context, c_int) -> bool,
    pub(super) stub: unsafe extern "C" fn(*const Context, c_int) -> c_int,
}

pub(super) struct Outcomes<'a> {
    api: &'a OutcomeApi,
    lookup: &'a Lookup,
    context: &'a Context,
}

impl Lookup {
    pub(super) fn outcomes<'a>(&'a self, context: &'a Context) -> Outcomes<'a> {
        Outcomes {
            api: &self.outcome_api,
            lookup: self,
            context,
        }
    }
}

fn plain(exact: bool) -> Use {
    Use {
        reference: ptr::null(),
        has_params: false,
        position: Where {
            type_segment: 0,
            member_segment: 0,
        },
        exact,
        exact_type: false,
    }
}

impl Outcomes<'_> {
    fn entity(&self, id: c_int) -> Entity {
        unsafe { (self.api.entity)(self.context, id) }
    }

    fn members(
        &self,
        entity: c_int,
        query: &Query,
        usage: &Use,
    ) -> (c_int, Resolution) {
        let mut result = Resolution::unresolved(MISSING);
        borrowed(&result);
        let status = unsafe {
            (self.lookup.members_result)(
                self.context,
                entity,
                borrowed(query),
                borrowed(usage),
                &mut result,
            )
        };
        (status, result)
    }

    pub(super) fn constructor(&self, entity: c_int, usage: &Use) -> Resolution {
        let declaration = self.entity(entity);
        let query = Query {
            name: declaration.name,
            arity: NONE,
            constructors: true,
            kind: b'c',
            ..Query::default()
        };
        let (status, result) = self.members(entity, &query, usage);
        let value_type = matches!(declaration.kind, b's' | b't');
        if status == MEMBER_RESOLVED {
            let second = !usage.has_params
                && value_type
                && result.status == OK
                && !unsafe {
                    (self.api.default_constructor)(self.context, entity)
                };
            return if second {
                Resolution::ambiguous(SCOPE_AMBIGUITY)
            } else {
                result
            };
        }
        if status == MEMBER_INVISIBLE {
            return Resolution::unresolved(TEST_ONLY);
        }
        if declaration.incomplete {
            return Resolution::unresolved(GRAPH_GAP);
        }
        let supplied = value_type
            || (status == NO_MEMBER && matches!(declaration.kind, b'c' | b'r'));
        let reference = if usage.has_params {
            // SAFETY: A usage with parameters borrows a complete parsed cref.
            Some(unsafe { &*usage.reference })
        } else {
            None
        };
        if supplied
            && reference.is_none_or(|reference| reference.param_count == 0)
        {
            return Resolution::unresolved(GRAPH_GAP);
        }
        if matches!(declaration.kind, b'r' | b't')
            && let Some(reference) = reference
            && reference.param_count == 1
        {
            let written = CStr::from_bytes_until_nul(&reference.params[0])
                .expect("a parsed parameter is NUL-terminated");
            let name = unsafe { CStr::from_ptr(declaration.name) };
            if written == name {
                return Resolution::unresolved(GRAPH_GAP);
            }
        }
        Resolution::unresolved(MISSING)
    }

    pub(super) fn static_constructor(
        &self,
        entity: c_int,
        exact: bool,
    ) -> Resolution {
        let query = Query {
            name: self.entity(entity).name,
            arity: NONE,
            constructors: true,
            statics: true,
            kind: b'c',
            ..Query::default()
        };
        match self.members(entity, &query, &plain(exact)) {
            (MEMBER_RESOLVED, result) => result,
            (MEMBER_INVISIBLE, _) => Resolution::unresolved(TEST_ONLY),
            _ => self.member_unfound(entity, ptr::null(), NONE),
        }
    }

    pub(super) fn accessor(
        &self,
        entity: c_int,
        segment: &Segment,
        exact: bool,
    ) -> Option<Resolution> {
        if segment.arity > 0 {
            return None;
        }
        // SAFETY: A parsed segment has a NUL-terminated name buffer.
        let name =
            unsafe { CStr::from_ptr(segment.name.as_ptr().cast()) }.to_bytes();
        for (prefix, kind) in [
            (b"get_".as_slice(), b'p'),
            (b"set_".as_slice(), b'p'),
            (b"add_".as_slice(), b'e'),
            (b"remove_".as_slice(), b'e'),
        ] {
            let Some(field) =
                name.strip_prefix(prefix).filter(|field| !field.is_empty())
            else {
                continue;
            };
            let query = Query {
                // SAFETY: The matched prefix fits in the NUL-terminated buffer.
                name: unsafe { segment.name.as_ptr().add(prefix.len()) }.cast(),
                arity: NONE,
                kind,
                ..Query::default()
            };
            if let Some(result) = self.lookup.matched_member(
                self.context,
                entity,
                &query,
                &plain(exact),
            ) {
                return Some(result);
            }
            if kind == b'p'
                && field == b"Item"
                && unsafe {
                    (self.lookup.special)(
                        self.context,
                        entity,
                        ffi_output::c_str(c"this"),
                    )
                }
            {
                return Some(Resolution::unresolved(GRAPH_GAP));
            }
        }
        None
    }

    pub(super) fn stub(
        &self,
        entity: c_int,
        query: &Query,
        usage: &Use,
    ) -> Option<Resolution> {
        if !self.entity(entity).incomplete {
            return None;
        }
        let stub = unsafe { (self.api.stub)(self.context, entity) };
        if stub < 0 {
            return None;
        }
        let usage = Use {
            exact: false,
            exact_type: false,
            ..*usage
        };
        let (status, mut result) = self.members(stub, query, &usage);
        if status == MEMBER_RESOLVED && result.status == OK {
            result.exact = false;
            return Some(result);
        }
        None
    }

    pub(super) fn member_unfound(
        &self,
        entity: c_int,
        name: *const c_char,
        arity: c_int,
    ) -> Resolution {
        if !name.is_null() {
            let why = unsafe {
                (self.api.missing_part)(self.context, entity, name, arity)
            };
            if why >= 0 {
                return Resolution::ambiguous(why);
            }
        }
        let declaration = self.entity(entity);
        let reason = if declaration.incomplete {
            GRAPH_GAP
        } else if declaration.open {
            EXTERNAL
        } else {
            MISSING
        };
        Resolution::unresolved(reason)
    }

    pub(super) fn simple_unfound(&self) -> Resolution {
        if unsafe { (self.api.scope_open)(self.context) } {
            return Resolution::unresolved(EXTERNAL);
        }
        let mut local = self.context.enclosing_type;
        let mut hidden = false;
        while local >= 0 {
            let declaration =
                unsafe { (self.lookup.declarations)(self.context, local) };
            let entity = self.entity(declaration.entity);
            if entity.open {
                return Resolution::unresolved(EXTERNAL);
            }
            hidden |= entity.incomplete;
            local = declaration.outer;
        }
        Resolution::unresolved(if hidden { GRAPH_GAP } else { MISSING })
    }

    pub(super) fn namespace_result(&self) -> Resolution {
        Resolution::unresolved(GRAPH_GAP)
    }

    pub(super) fn namespace_unfound(&self, namespace: c_int) -> Resolution {
        let open = unsafe { (self.api.namespace_open)(self.context, namespace) };
        Resolution::unresolved(if open { EXTERNAL } else { MISSING })
    }

    pub(super) fn path_unfound(&self, path: &Path) -> Resolution {
        match path.status {
            PATH_RESULT => path.resolution,
            PATH_NAMESPACE_FAILURE => self.namespace_unfound(path.namespace),
            _ => {
                // SAFETY: The path walker publishes a parsed segment or NULL.
                let segment = unsafe { path.next.as_ref() };
                let (name, arity) = segment.map_or((ptr::null(), NONE), |seg| {
                    (seg.name.as_ptr().cast(), seg.arity)
                });
                self.member_unfound(path.entity, name, arity)
            }
        }
    }
}
