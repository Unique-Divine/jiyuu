//! Resolve the namespace or type path before a cref's final segment.

use super::{
    Context, EXTERNAL, Found, LOCAL, Lookup, MISSING, NONE, PATH_NAMESPACE,
    PATH_NAMESPACE_FAILURE, PATH_RESULT, PATH_TYPE, Path, Query, Resolution,
    Segment, TEST_ONLY, UNPARSEABLE, borrowed,
};
use crate::ffi_output;
use std::ffi::{CStr, c_int};
use std::slice;

const PATH_PARTIAL: c_int = 2;

impl Path {
    fn result(resolution: Resolution) -> Self {
        Self {
            status: PATH_RESULT,
            resolution,
            ..Self::default()
        }
    }
}

impl Lookup {
    fn path_from(
        &self,
        context: &Context,
        mut current: Path,
        segments: &[Segment],
    ) -> Path {
        for segment in segments {
            let name = segment.name.as_ptr().cast();
            let in_namespace = current.status == PATH_NAMESPACE;
            let mut found = Found::default();
            let child = if in_namespace && segment.arity <= 0 {
                let length = unsafe { CStr::from_ptr(name) }.to_bytes().len();
                unsafe {
                    (self.namespace_in_view)(
                        context,
                        current.namespace,
                        name,
                        length,
                    )
                }
            } else {
                NONE
            };
            let scope = if in_namespace {
                current.namespace
            } else {
                current.entity
            };
            unsafe {
                ffi_output::written(&raw const found, 1);
                (self.add_types)(
                    context,
                    in_namespace,
                    scope,
                    name,
                    segment.arity.max(0),
                    &raw mut found,
                );
            }
            if child >= 0 && found.count == 0 && !found.invisible {
                current.namespace = child;
                continue;
            }
            found.count += c_int::from(child >= 0);
            if found.count > 1 {
                return Path::result(Resolution::ambiguous(found.why));
            }
            if found.count == 0 {
                if found.invisible {
                    return Path::result(Resolution::unresolved(TEST_ONLY));
                }
                current.status = if in_namespace {
                    PATH_NAMESPACE_FAILURE
                } else {
                    PATH_PARTIAL
                };
                current.next = segment;
                return current;
            }
            current.status = PATH_TYPE;
            current.entity = found.first.id;
            if found.joined {
                current.joined = true;
                current.exact = false;
                current.in_namespace = false;
            }
        }
        current
    }

    pub(super) fn resolve_path(
        &self,
        context: &Context,
        segments: &[Segment],
        qualifier: bool,
    ) -> Path {
        if context.global {
            let root = Path {
                status: PATH_NAMESPACE,
                exact: true,
                in_namespace: true,
                ..Path::default()
            };
            return self.path_from(context, root, segments);
        }
        let Some((first, rest)) = segments.split_first() else {
            return Path::result(Resolution::unresolved(UNPARSEABLE));
        };
        let query = Query {
            types_only: true,
            ..Query::new(first, 0)
        };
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
            return Path::result(Resolution::ambiguous(found.why));
        }
        if found.count == 0 {
            return Path::result(if found.invisible {
                Resolution::unresolved(TEST_ONLY)
            } else if rest.is_empty() && !qualifier {
                unsafe { (self.simple_unfound)(context) }
            } else {
                let known_type =
                    unsafe { (self.known_type_name)(context, query.name) };
                Resolution::unresolved(if known_type {
                    MISSING
                } else {
                    EXTERNAL
                })
            });
        }

        let exact = (found.exact || (!rest.is_empty() && found.in_namespace))
            && !found.joined;
        let in_namespace = (found.exact || found.in_namespace) && !found.joined;
        let start = match found.first.kind {
            b'T' => Path {
                status: PATH_TYPE,
                entity: found.first.id,
                exact,
                in_namespace,
                joined: found.joined,
                ..Path::default()
            },
            b'N' => Path {
                status: PATH_NAMESPACE,
                namespace: found.first.id,
                exact,
                in_namespace,
                ..Path::default()
            },
            b'L' if rest.is_empty() => {
                return Path::result(Resolution {
                    status: LOCAL,
                    ..Resolution::default()
                });
            }
            b'L' => return Path::result(Resolution::unresolved(MISSING)),
            _ => return Path::result(Resolution::unresolved(EXTERNAL)),
        };
        self.path_from(context, start, rest)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_resolve_path(
    lookup: *const Lookup,
    context: *const Context,
    segments: *const Segment,
    count: c_int,
    qualifier: bool,
    out: *mut Path,
) {
    // SAFETY: The C entry point supplies the initialized segment slice and
    // keeps it alive while inspecting the returned path.
    let segments = if count <= 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(segments, count as usize) }
    };
    let path =
        unsafe { (&*lookup).resolve_path(&*context, segments, qualifier) };
    unsafe { ffi_output::write(out, path) };
}
