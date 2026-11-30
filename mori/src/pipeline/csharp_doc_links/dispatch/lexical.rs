//! Find the first lexical scope that declares a C# documentation reference name.

use super::{Candidate, Context, DeclaredType, Found, NONE, Query};
use crate::csharp_doc_links::{
    scope::{Using, UsingIndex, files::File},
    units::Unit,
};
use crate::ffi_output;
use std::ffi::{CStr, c_char, c_int};
use std::ptr;

type AddAliases = unsafe extern "C" fn(
    *const Context,
    *const Using,
    c_int,
    *const UsingIndex,
    *const Query,
    *mut Found,
);

type UsingStep = unsafe extern "C" fn(
    *const Context,
    c_int,
    *const Using,
    c_int,
    *const UsingIndex,
    *const Unit,
    *const Query,
    *mut Found,
);

unsafe fn local_directives(
    context: &Context,
    region: c_int,
) -> (*const Using, c_int, *const UsingIndex) {
    if region < 0 {
        return (ptr::null(), 0, ptr::null());
    }
    // SAFETY: The caller's file and requested region belong to the live index.
    let file = unsafe { &*context.file.cast::<File>() };
    let region = unsafe { &*file.regions.add(region as usize) };
    let count = region.using_end - region.using_start;
    let directives = if count > 0 {
        unsafe { file.usings.add(region.using_start as usize) }.cast_const()
    } else {
        ptr::null()
    };
    (directives, count, &raw const region.index)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_lexical_aliases(
    context: *const Context,
    units: *const Unit,
    region: c_int,
    globals: bool,
    query: *const Query,
    found: *mut Found,
    add: AddAliases,
) {
    // SAFETY: The callback borrows the live lookup and directive records for this call.
    let (directives, count, index) =
        unsafe { local_directives(&*context, region) };
    if count > 0 {
        unsafe { add(context, directives, count, index, query, found) };
    }
    if globals {
        let unit = unsafe { &*units.add((*context).unit as usize) };
        unsafe {
            add(
                context,
                unit.usings,
                unit.using_count,
                &raw const unit.using_index,
                query,
                found,
            )
        };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_lexical_usings(
    context: *const Context,
    units: *const Unit,
    region: c_int,
    globals: bool,
    query: *const Query,
    found: *mut Found,
    step: UsingStep,
) -> bool {
    // SAFETY: The lookup supplies the current region and unit when requested.
    let (directives, count, index) =
        unsafe { local_directives(&*context, region) };
    let unit = if globals {
        unsafe { units.add((*context).unit as usize) }
    } else {
        ptr::null()
    };
    if count == 0 && unit.is_null() {
        return false;
    }
    unsafe {
        step(
            context, region, directives, count, index, unit, query, found,
        )
    };
    true
}

#[repr(C)]
struct Region {
    namespace: c_int,
    parent: c_int,
}

#[repr(C)]
struct ScopeApi {
    method_owner: unsafe extern "C" fn(*const Context) -> c_int,
    parameter: unsafe extern "C" fn(
        *const Context,
        c_int,
        *const c_char,
        usize,
    ) -> bool,
    declaration: unsafe extern "C" fn(*const Context, c_int) -> DeclaredType,
    level_entity:
        unsafe extern "C" fn(*const Context, c_int, *const Query, *mut Found),
    region: unsafe extern "C" fn(*const Context, c_int) -> Region,
    namespace_parent: unsafe extern "C" fn(*const Context, c_int) -> c_int,
    namespace_types:
        unsafe extern "C" fn(*const Context, c_int, *const Query, *mut Found),
    namespace_child: unsafe extern "C" fn(
        *const Context,
        c_int,
        *const c_char,
        usize,
    ) -> c_int,
    aliases: unsafe extern "C" fn(
        *const Context,
        c_int,
        bool,
        *const Query,
        *mut Found,
    ),
    usings: unsafe extern "C" fn(
        *const Context,
        c_int,
        bool,
        *const Query,
        *mut Found,
    ) -> bool,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NameLookup {
    found: Found,
    through_static: bool,
    visits: u64,
}

impl Found {
    pub(in crate::csharp_doc_links) fn add(&mut self, kind: u8, id: c_int) {
        if self.count > 0 && self.first.kind == kind && self.first.id == id {
            return;
        }
        if self.count == 0 {
            self.first = Candidate { kind, id };
        }
        self.count += 1;
    }

    fn settle(&mut self, invisible: &mut bool) -> bool {
        *invisible |= self.invisible;
        self.invisible = false;
        self.count > 0
    }
}

struct Scopes<'a> {
    api: &'a ScopeApi,
    context: &'a Context,
    query: &'a Query,
    name_length: usize,
}

impl Scopes<'_> {
    fn parameter(&self, owner: c_int) -> bool {
        self.query.arity <= 0
            && unsafe {
                (self.api.parameter)(
                    self.context,
                    owner,
                    self.query.name,
                    self.name_length,
                )
            }
    }

    fn aliases(&self, region: c_int, global_usings: bool, found: &mut Found) {
        unsafe {
            (self.api.aliases)(
                self.context,
                region,
                global_usings,
                self.query,
                found,
            )
        };
    }

    fn lookup(&self) -> NameLookup {
        let mut result = NameLookup::default();
        let found = &mut result.found;
        let mut invisible = false;
        if self.query.arity <= 0 && self.context.member >= 0 {
            let owner = unsafe { (self.api.method_owner)(self.context) };
            if self.parameter(owner) {
                found.add(b'L', NONE);
                return result;
            }
        }

        let mut local = self.context.enclosing_type;
        while local >= 0 {
            result.visits += 1;
            if self.parameter(local) {
                found.add(b'L', NONE);
                return result;
            }
            let declared =
                unsafe { (self.api.declaration)(self.context, local) };
            unsafe {
                (self.api.level_entity)(
                    self.context,
                    declared.entity,
                    self.query,
                    found,
                )
            };
            if found.settle(&mut invisible) {
                return result;
            }
            local = declared.outer;
        }

        let mut region = self.context.region;
        let mut namespace =
            unsafe { (self.api.region)(self.context, region) }.namespace;
        loop {
            result.visits += 1;
            unsafe {
                (self.api.namespace_types)(
                    self.context,
                    namespace,
                    self.query,
                    found,
                )
            };
            if self.query.arity <= 0 {
                let child = unsafe {
                    (self.api.namespace_child)(
                        self.context,
                        namespace,
                        self.query.name,
                        self.name_length,
                    )
                };
                if child >= 0 {
                    found.add(b'N', child);
                }
            }
            let local_region = (region >= 0)
                .then(|| unsafe { (self.api.region)(self.context, region) });
            let here = local_region.filter(|local| local.namespace == namespace);
            let asked = if here.is_some() && region != self.context.skip_region {
                region
            } else {
                NONE
            };
            let global_usings = namespace == 0 && self.context.unit >= 0;

            if found.count > 0 {
                // An alias beside a type or namespace of the same name is ambiguous.
                let mut alias = Found::default();
                self.aliases(asked, global_usings, &mut alias);
                found.count += c_int::from(alias.count > 0);
                found.in_namespace = true;
            }
            if found.settle(&mut invisible) {
                return result;
            }
            self.aliases(asked, global_usings, found);
            if found.settle(&mut invisible) {
                found.exact = true;
                return result;
            }

            let mut step = Found::default();
            if unsafe {
                (self.api.usings)(
                    self.context,
                    asked,
                    global_usings,
                    self.query,
                    &mut step,
                )
            } {
                found.first = step.first;
                found.count = step.count;
                found.invisible = step.invisible;
                found.why = step.why;
                found.joined |= step.joined;
            }
            if found.settle(&mut invisible) {
                result.through_static = found.first.kind == b'M';
                return result;
            }
            if let Some(here) = here {
                region = here.parent;
            }
            if namespace == 0 {
                break;
            }
            namespace =
                unsafe { (self.api.namespace_parent)(self.context, namespace) };
        }
        found.invisible = invisible;
        result
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_lookup_name(
    api: *const ScopeApi,
    context: *const Context,
    query: *const Query,
    out: *mut NameLookup,
) {
    // SAFETY: The lookup borrows the index, query name and output for this call.
    let (api, context, query) = unsafe { (&*api, &*context, &*query) };
    let name_length = unsafe { CStr::from_ptr(query.name) }.count_bytes();
    let result = Scopes {
        api,
        context,
        query,
        name_length,
    }
    .lookup();
    unsafe { ffi_output::write(out, result) };
}
