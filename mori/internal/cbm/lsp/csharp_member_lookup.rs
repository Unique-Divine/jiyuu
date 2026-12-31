//! C# method lookup across partial types, parents, and imports.

use std::ffi::{CStr, c_int, c_void};
use std::ptr;

use crate::csharp_type_names::{
    CSharpContext, Name, TypeCandidate, cbm_cs_name_view,
    cbm_cs_resolve_type_name, cbm_cs_type_candidate, name, visit_short_types,
};
use crate::go_eval::native::{TYPE_FUNC, TYPE_NAMED, TYPE_TEMPLATE, Type};
use crate::native_type_registry::{
    RegisteredFunc, TypeRegistry, cbm_registry_lookup_method,
    cbm_registry_lookup_type,
};

const WALK_LIMIT: usize = 32;
const USING_STATIC: c_int = 1;

type Method = *const RegisteredFunc;

#[repr(C)]
struct ExtensionCandidate {
    row: Method,
    short: Name,
    receiver: Name,
    signature: Type,
    index: c_int,
}

unsafe extern "C" {
    pub(crate) fn cbm_cs_method_qn(row: Method) -> Name;
    fn cbm_cs_visit_extension_candidates(
        registry: *const TypeRegistry,
        method: Name,
        visit: unsafe extern "C" fn(*mut c_void, ExtensionCandidate),
        data: *mut c_void,
    );
}

/// The registry lends the list and the parent names through its terminator.
unsafe fn parents<'a>(mut next: *const Name) -> impl Iterator<Item = &'a CStr> {
    std::iter::from_fn(move || {
        // SAFETY: A non-null list holds terminated pointers owned by the registry.
        unsafe {
            let parent = name(*next.as_ref()?)?;
            next = next.add(1);
            Some(parent)
        }
    })
}

/// How another type with the same full name relates to the receiver's type.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Relation {
    /// The same type.
    Part,
    /// A type with another number of type parameters.
    Namesake,
    /// The type of another project.
    Copy,
}

impl Relation {
    fn between(owner: &TypeCandidate, other: &TypeCandidate) -> Self {
        if owner.type_param_count != other.type_param_count {
            Self::Namesake
        } else if owner.is_same_type(other) {
            Self::Part
        } else {
            Self::Copy
        }
    }
}

/// A type and the others with its full name.
struct Family {
    owner: TypeCandidate,
    /// In the order of `Relation` and then of their names. The registry's order
    /// is that in which the file system lists the files.
    others: [Option<TypeCandidate>; WALK_LIMIT],
}

impl Family {
    /// The registry lends the rows for as long as the family is in use.
    unsafe fn of(registry: *const TypeRegistry, owner: TypeCandidate) -> Self {
        let mut others = [None; WALK_LIMIT];
        let mut count = 0;
        // SAFETY: The registry owns all names of its rows.
        unsafe {
            if let Some(namespace) =
                name(owner.namespace).filter(|ns| !ns.is_empty())
                && let Some(short) = name(owner.short)
            {
                let key = |other: &TypeCandidate| {
                    (Relation::between(&owner, other), name(other.qualified))
                };
                visit_short_types(registry, short, |candidate| {
                    if name(candidate.short) == Some(short)
                        && name(candidate.namespace) == Some(namespace)
                        && name(candidate.qualified).is_some()
                        && name(candidate.qualified) != name(owner.qualified)
                    {
                        let at = others[..count].partition_point(|other| {
                            other.as_ref().map(key) < Some(key(&candidate))
                        });
                        if at < WALK_LIMIT {
                            count = WALK_LIMIT.min(count + 1);
                            others[at..count].rotate_right(1);
                            others[at] = Some(candidate);
                        }
                    }
                    true
                });
            }
        }
        Self { owner, others }
    }

    fn related(
        &self,
        relation: Relation,
    ) -> impl Iterator<Item = TypeCandidate> + Clone + '_ {
        self.others.iter().flatten().copied().filter(move |other| {
            Relation::between(&self.owner, other) == relation
        })
    }

    fn parts(&self) -> impl Iterator<Item = TypeCandidate> + Clone + '_ {
        std::iter::once(self.owner).chain(self.related(Relation::Part))
    }
}

/// Look for a method in the types themselves and then in their parents.
unsafe fn search(
    registry: *const TypeRegistry,
    types: impl Iterator<Item = TypeCandidate> + Clone,
    method: &CStr,
) -> Method {
    // SAFETY: The registry lends the types and their parents.
    unsafe {
        for declaration in types.clone() {
            let result = cbm_registry_lookup_method(
                registry,
                declaration.qualified,
                method.as_ptr(),
            );
            if !result.is_null() {
                return result;
            }
        }

        // The frontier is LIFO, so parents go in backwards. C# lists the base
        // class first, and its methods come before those of the interfaces.
        let mut frontier = [c""; WALK_LIMIT];
        let mut pending = 0;
        for declaration in types {
            for parent in parents(declaration.parents).take(WALK_LIMIT - pending)
            {
                frontier[pending] = parent;
                pending += 1;
            }
        }
        frontier[..pending].reverse();
        let mut visited = [c""; WALK_LIMIT];
        let mut count = 0;
        while pending > 0 && count < WALK_LIMIT {
            pending -= 1;
            let parent = frontier[pending];
            if visited[..count].contains(&parent) {
                continue;
            }
            visited[count] = parent;
            count += 1;
            let declaration =
                cbm_registry_lookup_type(registry, parent.as_ptr());
            if declaration.is_null() {
                let result = cbm_registry_lookup_method(
                    registry,
                    parent.as_ptr(),
                    method.as_ptr(),
                );
                if !result.is_null() {
                    return result;
                }
                continue;
            }
            // A parent can be `partial` too, with parts in several files.
            let family =
                Family::of(registry, cbm_cs_type_candidate(declaration, -1));
            let first = pending;
            for part in family.parts() {
                let result = cbm_registry_lookup_method(
                    registry,
                    part.qualified,
                    method.as_ptr(),
                );
                if !result.is_null() {
                    return result;
                }
                for parent in parents(part.parents).take(WALK_LIMIT - pending) {
                    frontier[pending] = parent;
                    pending += 1;
                }
            }
            frontier[first..pending].reverse();
        }
        ptr::null()
    }
}

unsafe fn lookup(
    registry: *const TypeRegistry,
    receiver: &CStr,
    method: &CStr,
) -> Method {
    // SAFETY: The context lends the registry and terminated lookup keys.
    unsafe {
        let own = cbm_registry_lookup_method(
            registry,
            receiver.as_ptr(),
            method.as_ptr(),
        );
        if !own.is_null() {
            return own;
        }
        let owner = cbm_registry_lookup_type(registry, receiver.as_ptr());
        if owner.is_null() {
            return ptr::null();
        }
        let owner = cbm_cs_type_candidate(owner, -1);
        let family = Family::of(registry, owner);
        let parts = family.parts();
        // `Box<T> : Box` has only the bare name of its base. A constructor,
        // which has the name of the type, is not inherited.
        let extends_namesake = Some(method) != name(owner.short)
            && parts.clone().any(|part| {
                parents(part.parents).any(|parent| {
                    Some(parent) == name(owner.short)
                        || Some(parent) == name(part.qualified)
                })
            });
        let namesakes = family
            .related(Relation::Namesake)
            .filter(|_| extends_namesake);
        let result = search(registry, parts.chain(namesakes), method);
        if !result.is_null() {
            return result;
        }
        let result = search(registry, family.related(Relation::Copy), method);
        if !result.is_null() {
            return result;
        }

        if receiver != c"System.Object" {
            return cbm_registry_lookup_method(
                registry,
                c"System.Object".as_ptr(),
                method.as_ptr(),
            );
        }
        ptr::null()
    }
}

/// C lends the context and the two lookup keys.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_cs_lookup_method(
    ctx: *const CSharpContext,
    receiver: Name,
    method: Name,
) -> Method {
    unsafe {
        let (Some(receiver), Some(method)) = (name(receiver), name(method))
        else {
            return ptr::null();
        };
        lookup(cbm_cs_name_view(ctx).registry, receiver, method)
    }
}

/// The context and lookup key must be valid, and the flag may be null.
pub(crate) unsafe fn cbm_cs_lookup_using_static_method(
    ctx: *mut CSharpContext,
    method: Name,
    ambiguous: *mut bool,
) -> Method {
    unsafe {
        if !ambiguous.is_null() {
            ambiguous.write(false);
        }
        let Some(method) = name(method) else {
            return ptr::null();
        };
        if ctx.is_null() {
            return ptr::null();
        }
        let view = cbm_cs_name_view(ctx);
        let mut only = None;
        for using in view
            .usings()
            .iter()
            .filter(|using| using.kind == USING_STATIC)
        {
            let resolved = cbm_cs_resolve_type_name(ctx, using.target);
            let host = if resolved.is_null() {
                using.target
            } else {
                resolved
            };
            let Some(host) = name(host) else {
                continue;
            };
            let method = lookup(view.registry, host, method);
            if method.is_null() {
                continue;
            }
            let Some(qualified) = name(cbm_cs_method_qn(method)) else {
                continue;
            };
            if only.is_some_and(|(_, previous)| previous != qualified) {
                if !ambiguous.is_null() {
                    ambiguous.write(true);
                }
                return ptr::null();
            }
            only = Some((method, qualified));
        }
        only.map_or(ptr::null(), |(method, _)| method)
    }
}

struct ExtensionLookup<'a> {
    registry: *const TypeRegistry,
    receiver: &'a CStr,
    method: &'a CStr,
    best: Option<(c_int, Method)>,
}

unsafe extern "C" fn visit_extension(
    data: *mut c_void,
    candidate: ExtensionCandidate,
) {
    // SAFETY: The synchronous native walk lends its function rows and the
    // context below. Each tagged type is read through its active member.
    unsafe {
        let lookup = &mut *data.cast::<ExtensionLookup<'_>>();
        let sig = candidate.signature;
        if name(candidate.short) != Some(lookup.method)
            || !candidate.receiver.is_null()
            || sig.is_null()
            || (*sig).kind != TYPE_FUNC
        {
            return;
        }
        let sig = (*sig).data.signature;
        let Some(&first) = sig.params.as_ref().filter(|first| !first.is_null())
        else {
            return;
        };
        let Some(param_name) =
            sig.param_names.as_ref().and_then(|&param| name(param))
        else {
            return;
        };
        if !param_name.to_bytes().starts_with(b"this") {
            return;
        }

        let (target, matches_object) = match (*first).kind {
            TYPE_NAMED => (name((*first).data.name), true),
            TYPE_TEMPLATE => (name((*first).data.template.name), false),
            _ => return,
        };
        let Some(target) = target else {
            return;
        };
        let mut matches = target == lookup.receiver
            || (matches_object && target == c"System.Object");
        if !matches {
            let row = cbm_registry_lookup_type(
                lookup.registry,
                lookup.receiver.as_ptr(),
            );
            if !row.is_null() {
                matches = parents(cbm_cs_type_candidate(row, -1).parents)
                    .any(|parent| parent == target);
            }
        }
        // The candidate's row index breaks ties, independent of bucket order.
        if matches
            && lookup.best.is_none_or(|(index, _)| candidate.index < index)
        {
            lookup.best = Some((candidate.index, candidate.row));
        }
    }
}

/// C lends the context and both lookup keys.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_cs_lookup_extension(
    ctx: *const CSharpContext,
    receiver: Name,
    method: Name,
) -> Method {
    unsafe {
        let registry = cbm_cs_name_view(ctx).registry;
        let (Some(receiver), Some(method)) = (name(receiver), name(method))
        else {
            return ptr::null();
        };
        if registry.is_null() {
            return ptr::null();
        }
        let mut lookup = ExtensionLookup {
            registry,
            receiver,
            method,
            best: None,
        };
        cbm_cs_visit_extension_candidates(
            registry,
            method.as_ptr(),
            visit_extension,
            (&raw mut lookup).cast(),
        );
        lookup.best.map_or(ptr::null(), |(_, method)| method)
    }
}
