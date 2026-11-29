//! Match Python import syntax against the graph's import rows.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::ffi_output;
use crate::go_eval::native::Type;
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::Arena;
use crate::node_helpers::cbm_arena_strndup;

type Name = *const c_char;
type Context = *mut c_void;
type Qualify = unsafe extern "C" fn(*mut Arena, Name, Name) -> Name;
type BindPrefix = unsafe extern "C" fn(Context, Name, Name);

const UNKNOWN: c_int = 0;
const DIRECT: c_int = 1;
const ALIASED: c_int = 2;
const FROM: c_int = 3;
const UNCLASSIFIED: c_int = 5;

#[repr(C)]
struct Match {
    count: c_int,
    kind: c_int,
    canonical: Name,
}

impl Match {
    fn add(&mut self, kind: c_int, canonical: Name) {
        self.count += 1;
        if self.count == 1 {
            self.kind = kind;
            self.canonical = canonical;
        }
    }
}

#[repr(C)]
struct Source {
    arena: *mut Arena,
    bytes: *const u8,
    len: c_int,
}

struct File<'a> {
    arena: *mut Arena,
    source: &'a [u8],
    qualify: Qualify,
}

pub(crate) fn module(statement: Node<'_>) -> Option<Node<'_>> {
    statement.field(c"module_name").or_else(|| {
        statement.named_children().find(|child| {
            matches!(
                child.kind().to_bytes(),
                b"dotted_name" | b"relative_import"
            )
        })
    })
}

fn has_boundary_suffix(name: &CStr, suffix: &CStr) -> bool {
    let suffix = suffix.to_bytes();
    let dots = suffix.iter().take_while(|&&byte| byte == b'.').count();
    let suffix = &suffix[dots..];
    !suffix.is_empty()
        && name
            .to_bytes()
            .strip_suffix(suffix)
            .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with(b"."))
}

fn copy_text(arena: *mut Arena, text: &[u8]) -> Name {
    // SAFETY: The C allocator copies this live source slice into the arena.
    unsafe { cbm_arena_strndup(arena.cast(), text.as_ptr().cast(), text.len()) }
}

fn matches_root(name: &CStr, root: &CStr) -> bool {
    name.to_bytes()
        .strip_prefix(root.to_bytes())
        .is_some_and(|tail| tail.is_empty() || tail.starts_with(b"."))
}

fn inferred_from_style(local: &CStr, qn: &CStr) -> bool {
    qn.to_bytes()
        .strip_suffix(local.to_bytes())
        .is_some_and(|prefix| prefix.ends_with(b"."))
}

impl File<'_> {
    fn copy(&self, node: Option<Node<'_>>) -> Name {
        node.and_then(|node| node.text(self.source))
            .map_or(ptr::null(), |text| copy_text(self.arena, text))
    }

    fn matches(&self, node: Option<Node<'_>>, expected: &CStr) -> bool {
        node.and_then(|node| node.text(self.source)) == Some(expected.to_bytes())
    }

    fn canonical_from(
        &self,
        statement: Node<'_>,
        imported: Option<Node<'_>>,
        incoming: &CStr,
    ) -> Name {
        let Some(imported) = imported else {
            return ptr::null();
        };
        let member = self.copy(Some(imported));
        let source_module = self.copy(module(statement));
        // SAFETY: Non-null text was copied as a live C string.
        unsafe {
            if member.is_null() || *member == 0 {
                return ptr::null();
            }
            let suffix = if source_module.is_null() {
                None
            } else {
                let bytes = CStr::from_ptr(source_module).to_bytes();
                let dots =
                    bytes.iter().take_while(|&&byte| byte == b'.').count();
                (dots < bytes.len())
                    .then(|| CStr::from_ptr(source_module.add(dots)))
            };
            let full = suffix.map_or(member, |suffix| {
                (self.qualify)(self.arena, suffix.as_ptr(), member)
            });
            if full.is_null() {
                return ptr::null();
            }
            if has_boundary_suffix(incoming, CStr::from_ptr(full)) {
                return incoming.as_ptr();
            }
            if suffix
                .is_some_and(|suffix| !has_boundary_suffix(incoming, suffix))
            {
                return ptr::null();
            }
            (self.qualify)(self.arena, incoming.as_ptr(), member)
        }
    }

    fn match_item(
        &self,
        statement: Node<'_>,
        item: Node<'_>,
        from_import: bool,
        local: &CStr,
        qn: &CStr,
        result: &mut Match,
    ) {
        let aliased = item.kind() == c"aliased_import";
        if !aliased
            && !matches!(item.kind().to_bytes(), b"identifier" | b"dotted_name")
        {
            return;
        }
        let name = if aliased {
            item.field(c"name")
        } else {
            Some(item)
        };
        let matches = if aliased {
            self.matches(item.field(c"alias"), local)
        } else if from_import {
            self.matches(Some(item), local)
        } else {
            let path = self.copy(Some(item));
            // SAFETY: A present path is the arena's NUL-terminated copy.
            !path.is_null()
                && matches_root(unsafe { CStr::from_ptr(path) }, local)
        };
        if !matches {
            return;
        }
        if from_import {
            let canonical = self.canonical_from(statement, name, qn);
            if canonical.is_null() {
                result.add(UNCLASSIFIED, qn.as_ptr());
            } else {
                result.add(FROM, canonical);
            }
        } else {
            let path = self.copy(name);
            // SAFETY: A present spelling is the arena's NUL-terminated copy.
            let kind = if !path.is_null()
                && has_boundary_suffix(qn, unsafe { CStr::from_ptr(path) })
            {
                if aliased { ALIASED } else { DIRECT }
            } else {
                UNCLASSIFIED
            };
            result.add(kind, qn.as_ptr());
        }
    }
}

/// # Safety
/// The caller lends a live statement and its tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_from_import_module(
    statement: *const RawNode,
) -> RawNode {
    // SAFETY: The statement and any returned child borrow the caller's tree.
    let statement = unsafe { Node::from_root(&*statement) };
    module(statement).map_or(RawNode::NULL, |child| *child.as_raw())
}

/// # Safety
/// Both pointers are null or valid C strings for the duration of the call.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_import_is_from_style(
    local: Name,
    qn: Name,
) -> bool {
    if local.is_null() || qn.is_null() {
        return false;
    }
    // SAFETY: C keeps both non-null strings alive.
    unsafe { inferred_from_style(CStr::from_ptr(local), CStr::from_ptr(qn)) }
}

/// # Safety
/// C supplies the source for both nodes, their live tree, and an initialized
/// match record. The local name and qualified path are live C strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_import_match_item(
    source: *const Source,
    statement: *const RawNode,
    item: *const RawNode,
    from_import: bool,
    local: Name,
    qn: Name,
    result: *mut Match,
    qualify: Qualify,
) {
    // SAFETY: The host owns the nodes, the result slot, the source and arena.
    unsafe {
        let source = &*source;
        let bytes = if source.bytes.is_null() || source.len <= 0 {
            &[]
        } else {
            std::slice::from_raw_parts(source.bytes, source.len as usize)
        };
        File {
            arena: source.arena,
            source: bytes,
            qualify,
        }
        .match_item(
            Node::from_root(&*statement),
            Node::from_root(&*item),
            from_import,
            CStr::from_ptr(local),
            CStr::from_ptr(qn),
            &mut *result,
        );
    }
}

fn bind_dotted_prefixes(
    arena: *mut Arena,
    context: Context,
    qn: &CStr,
    bind: BindPrefix,
) {
    let name = qn.to_bytes();
    let mut short = 0;
    for (i, &byte) in name.iter().enumerate() {
        if byte != b'.' {
            continue;
        }
        let prefix = copy_text(arena, &name[..i]);
        if prefix.is_null() {
            return;
        }
        // SAFETY: The leaf begins within the copied prefix or at its NUL.
        unsafe { bind(context, prefix.add(short), prefix) };
        short = i + 1;
    }
}

#[repr(C)]
struct BindNative {
    make_type: unsafe extern "C" fn(Context, Name, bool) -> Type,
    canonical: unsafe extern "C" fn(Context, c_int, *mut Name, Type) -> Type,
    exact_callable: unsafe extern "C" fn(Context, Name) -> Name,
    bind: unsafe extern "C" fn(Context, Name, Type, Name),
    prefix: BindPrefix,
}

/// # Safety
/// C supplies the live import row, callbacks, and owning context and arena.
/// Both spellings are null or live C strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_bind_import(
    context: Context,
    arena: *mut Arena,
    index: c_int,
    local: Name,
    qn: Name,
    kind: c_int,
    synthetic_fallback: bool,
    native: *const BindNative,
) {
    if local.is_null() || qn.is_null() {
        return;
    }
    // SAFETY: The host keeps the row and both names alive.
    unsafe {
        let native = &*native;
        let local = CStr::from_ptr(local);
        if local == c"*" {
            return;
        }
        let qn = CStr::from_ptr(qn);
        let from_style =
            kind == FROM || (kind == UNKNOWN && inferred_from_style(local, qn));
        let (name, named) = match kind {
            DIRECT => (local, false),
            ALIASED => (qn, false),
            _ => (qn, from_style || qn.to_bytes().contains(&b'.')),
        };
        let ty = (native.make_type)(context, name.as_ptr(), named);
        let mut target = qn.as_ptr();
        ffi_output::written(&target, 1);
        let ty = (native.canonical)(context, index, &mut target, ty);
        let callable = if from_style {
            (native.exact_callable)(context, target)
        } else {
            ptr::null()
        };
        (native.bind)(context, local.as_ptr(), ty, callable);
        if kind == DIRECT || synthetic_fallback {
            bind_dotted_prefixes(
                arena,
                context,
                CStr::from_ptr(target),
                native.prefix,
            );
        }
    }
}
