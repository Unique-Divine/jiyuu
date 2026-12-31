//! Resolve C# type names against the file context and the native registry.

use std::cell::Cell;
use std::cmp::Reverse;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::{ptr, slice};

use crate::go_eval::native::{TYPE_NAMED, Type};
use crate::native_type_registry::{
    Arena, RegisteredType, TypeRegistry, cbm_arena_alloc, cbm_arena_sprintf,
    cbm_arena_strdup, cbm_arena_strndup, cbm_registry_lookup_method,
    cbm_registry_lookup_type,
};

pub(crate) const USING_NAMESPACE: c_int = 0;
pub(crate) const USING_ALIAS: c_int = 2;
const VISIBLE_NAMESPACE_LIMIT: usize = 128;
const QUALIFIER_DEPTH_LIMIT: c_int = 8;

pub(crate) type Name = *const c_char;

#[repr(C)]
pub(crate) struct CSharpContext {
    _opaque: [u8; 0],
}

#[repr(C)]
pub(crate) struct Using {
    pub(crate) kind: c_int,
    local: Name,
    pub(crate) target: Name,
    _is_global: bool,
    in_namespace: bool,
}

#[repr(C)]
pub(crate) struct NameView {
    arena: *mut Arena,
    pub(crate) registry: *const TypeRegistry,
    usings: *const Using,
    using_count: c_int,
    namespace_count: c_int,
    enclosing_class: Name,
    module: Name,
    file_path: Name,
    type_param_names: *const Name,
    type_param_args: *const Type,
    type_param_count: c_int,
    qualifier_depth: c_int,
}

#[derive(Clone, Copy)]
#[repr(C)]
pub(crate) struct TypeCandidate {
    pub(crate) qualified: Name,
    pub(crate) short: Name,
    pub(crate) namespace: Name,
    pub(crate) parents: *const Name,
    index: c_int,
    pub(crate) type_param_count: u8,
    partial: bool,
    file_path: Name,
}

impl TypeCandidate {
    /// Whether two declarations with one full name can be the same type: parts
    /// of a `partial` one, or versions of it in one folder that `#if` or the
    /// project file chooses from.
    pub(crate) fn is_same_type(&self, other: &Self) -> bool {
        if self.type_param_count != other.type_param_count {
            return false;
        }
        // SAFETY: The registry keeps the paths live.
        let paths = unsafe { (name(self.file_path), name(other.file_path)) };
        self.partial && other.partial
            || matches!(paths, (Some(a), Some(b)) if in_one_folder(a, b))
    }
}

unsafe extern "C" {
    pub(crate) fn cbm_cs_name_view(ctx: *const CSharpContext) -> NameView;
    pub(crate) fn cs_namespace_qn(ctx: *mut CSharpContext) -> Name;
    fn cbm_cs_visit_short_types(
        registry: *const TypeRegistry,
        name: Name,
        visit: unsafe extern "C" fn(*mut c_void, TypeCandidate) -> bool,
        data: *mut c_void,
    );
    pub(crate) fn cbm_cs_type_candidate(
        row: *const RegisteredType,
        index: c_int,
    ) -> TypeCandidate;
    fn cbm_cs_type_param_count(row: *const RegisteredType) -> u8;
    fn cbm_cs_note_guessed_type(ctx: *mut CSharpContext, qualified: Name);
    pub(crate) fn cbm_cs_is_guessed_type(
        ctx: *const CSharpContext,
        qualified: Name,
    ) -> bool;
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
}

/// The caller keeps any non-null C string live for the returned borrow.
pub(crate) unsafe fn name<'a>(value: Name) -> Option<&'a CStr> {
    (!value.is_null()).then(|| unsafe { CStr::from_ptr(value) })
}

fn predefined(name: &CStr) -> Name {
    match name.to_bytes() {
        b"int" => c"System.Int32",
        b"uint" => c"System.UInt32",
        b"long" => c"System.Int64",
        b"ulong" => c"System.UInt64",
        b"short" => c"System.Int16",
        b"ushort" => c"System.UInt16",
        b"byte" => c"System.Byte",
        b"sbyte" => c"System.SByte",
        b"float" => c"System.Single",
        b"double" => c"System.Double",
        b"decimal" => c"System.Decimal",
        b"bool" => c"System.Boolean",
        b"char" => c"System.Char",
        b"string" => c"System.String",
        b"object" | b"dynamic" => c"System.Object",
        b"nint" => c"System.IntPtr",
        b"nuint" => c"System.UIntPtr",
        b"void" => c"System.Void",
        _ => return ptr::null(),
    }
    .as_ptr()
}

/// The caller provides a live arena that owns the result.
fn normalize(arena: *mut Arena, raw: &CStr) -> *mut c_char {
    let bytes = raw.to_bytes();
    let mut rest = bytes
        .strip_prefix(b"global::")
        .or_else(|| bytes.strip_prefix(b"::"))
        .unwrap_or(bytes);
    let len = rest.len() + 1;
    // SAFETY: The arena owns a writable allocation of at least `len` bytes.
    unsafe {
        let out = cbm_arena_alloc(arena, len).cast::<u8>();
        if out.is_null() {
            return out.cast();
        }
        let mut written = 0;
        while let Some((&byte, tail)) = rest.split_first() {
            if let Some(tail) = rest.strip_prefix(b"::") {
                out.add(written).write(b'.');
                rest = tail;
            } else {
                out.add(written).write(byte);
                rest = tail;
            }
            written += 1;
        }
        out.add(written).write(0);
        cbm_ffi_mark_written(out.cast(), written + 1);
        out.cast()
    }
}

fn strip_generics(arena: *mut Arena, name: &CStr) -> *mut c_char {
    // SAFETY: The caller lends a live arena and `name` covers every byte copied.
    unsafe {
        if let Some(end) = name.to_bytes().iter().position(|&byte| byte == b'<')
        {
            cbm_arena_strndup(arena, name.as_ptr(), end)
        } else {
            cbm_arena_strdup(arena, name.as_ptr())
        }
    }
}

/// The number of type arguments of the name that `strip_generics` keeps: 1 for
/// `Box<int>` and `Box<int>.Empty`, 2 for `Box<,>`, and none for `Box`.
fn type_arg_count(raw: &CStr) -> u8 {
    let mut depth = 0;
    let mut count = 0_u8;
    let bytes = raw.to_bytes().iter().copied();
    for byte in bytes.skip_while(|&byte| byte != b'<') {
        match byte {
            b'<' | b'(' | b'[' => {
                depth += 1;
                count = count.max(1);
            }
            b'>' | b')' | b']' => depth -= 1,
            b',' if depth == 1 => count = count.saturating_add(1),
            _ => {}
        }
        if depth == 0 {
            break;
        }
    }
    count
}

/// How many leading parts two names or paths share.
fn shared_parts(a: &CStr, b: &CStr, separator: u8) -> usize {
    let end = |byte: &u8| *byte == separator;
    a.to_bytes()
        .split(end)
        .zip(b.to_bytes().split(end))
        .take_while(|(a, b)| a == b)
        .count()
}

/// Whether two paths name files of one folder.
fn in_one_folder(a: &CStr, b: &CStr) -> bool {
    fn folder(path: &CStr) -> &[u8] {
        let path = path.to_bytes();
        let slash = path.iter().rposition(|&byte| byte == b'/');
        &path[..slash.unwrap_or(0)]
    }
    folder(a) == folder(b)
}

/// The short name is a suffix of the same NUL-terminated string.
pub(crate) fn name_parts(name: &CStr) -> (Option<usize>, &CStr) {
    let dot = name.to_bytes().iter().rposition(|&byte| byte == b'.');
    let start = dot.map_or(0, |dot| dot + 1);
    // SAFETY: The tail ends in the source string's only NUL.
    let short = unsafe {
        CStr::from_bytes_with_nul_unchecked(&name.to_bytes_with_nul()[start..])
    };
    (dot, short)
}

struct TypeNames<'a> {
    view: &'a NameView,
    ctx: *mut CSharpContext,
    usings: &'a [Using],
    /// The number of type arguments that a declaration must take, or `None`
    /// when any number will do.
    type_args: Cell<Option<u8>>,
    /// Whether a declaration with another number was passed over.
    passed_over: Cell<bool>,
    /// Whether several types with the same full name are left, as near to the
    /// file as each other.
    undecided: Cell<bool>,
}

impl NameView {
    /// How near the type is to this file: the shared parts of their paths, then of
    /// their names. By name alone, `Lib/Core/` would be nearer to `Lib.Core/` than
    /// to `Lib/`. The names tell that `Lib.Core.Tests/` belongs to `Lib.Core/`.
    ///
    /// # Safety
    ///
    /// The file context and the registry of the candidate are live.
    unsafe fn nearness(&self, candidate: &TypeCandidate) -> (usize, usize) {
        let shared = |own, other, separator| {
            // SAFETY: The caller keeps both strings live.
            let (own, other) = unsafe { (name(own), name(other)) };
            shared_parts(own.unwrap_or(c""), other.unwrap_or(c""), separator)
        };
        (
            shared(self.file_path, candidate.file_path, b'/'),
            shared(self.module, candidate.qualified, b'.'),
        )
    }

    /// The file context that supplied this view remains live for the borrow.
    pub(crate) unsafe fn usings(&self) -> &[Using] {
        if self.using_count > 0 {
            unsafe {
                slice::from_raw_parts(self.usings, self.using_count as usize)
            }
        } else {
            &[]
        }
    }
}

/// The registry and its candidate rows live until the visitor returns.
pub(crate) unsafe fn visit_short_types<F: FnMut(TypeCandidate) -> bool>(
    registry: *const TypeRegistry,
    short: &CStr,
    mut visit: F,
) {
    unsafe extern "C" fn visit_row<F: FnMut(TypeCandidate) -> bool>(
        opaque: *mut c_void,
        row: TypeCandidate,
    ) -> bool {
        // SAFETY: The synchronous iterator borrows the closure below.
        unsafe { (&mut *opaque.cast::<F>())(row) }
    }
    if !registry.is_null() {
        // SAFETY: The native iterator borrows the registry, key and closure.
        unsafe {
            cbm_cs_visit_short_types(
                registry,
                short.as_ptr(),
                visit_row::<F>,
                (&raw mut visit).cast(),
            )
        };
    }
}

impl<'a> TypeNames<'a> {
    /// The view's context remains live for the borrow, and `raw` can carry type
    /// arguments.
    unsafe fn new(
        ctx: *mut CSharpContext,
        view: &'a NameView,
        raw: &CStr,
    ) -> Self {
        Self {
            view,
            ctx,
            // SAFETY: The caller keeps the context live.
            usings: unsafe { view.usings() },
            type_args: Cell::new(Some(type_arg_count(raw))),
            passed_over: Cell::new(false),
            undecided: Cell::new(false),
        }
    }

    fn takes_type_args(&self, type_param_count: u8) -> bool {
        let fits = self
            .type_args
            .get()
            .is_none_or(|count| count == type_param_count);
        if !fits {
            self.passed_over.set(true);
        }
        fits
    }

    fn registered(&self, name: Name) -> bool {
        if self.view.registry.is_null() || name.is_null() {
            return false;
        }
        // SAFETY: The registry and the name live for the lookup.
        unsafe {
            let row = cbm_registry_lookup_type(self.view.registry, name);
            !row.is_null() && self.takes_type_args(cbm_cs_type_param_count(row))
        }
    }

    fn join(&self, prefix: Name, name: Name) -> Name {
        // SAFETY: The file owns the arena and both terminated names.
        unsafe {
            cbm_arena_sprintf(self.view.arena, c"%s.%s".as_ptr(), prefix, name)
        }
    }

    fn namespace(&self) -> Name {
        // SAFETY: `ctx` is the live file context borrowed by the entry point.
        unsafe { cs_namespace_qn(self.ctx) }
    }

    fn enclosing_namespaces(&self) -> impl Iterator<Item = &CStr> {
        let mut previous: Option<&CStr> = None;
        std::iter::from_fn(move || {
            let current = if let Some(namespace) = previous {
                let end = namespace
                    .to_bytes()
                    .iter()
                    .rposition(|&byte| byte == b'.')?;
                // SAFETY: The namespace is live and contains the copied prefix.
                unsafe {
                    cbm_arena_strndup(self.view.arena, namespace.as_ptr(), end)
                }
            } else if self.view.namespace_count > 0 {
                self.namespace()
            } else {
                ptr::null()
            };
            // SAFETY: Each name is owned by the context arena.
            let namespace =
                unsafe { name(current) }.filter(|ns| !ns.is_empty())?;
            previous = Some(namespace);
            Some(namespace)
        })
    }

    fn type_param(&self, bare: &CStr) -> Option<Name> {
        // SAFETY: The context owns both parallel arrays and their rows. Read
        // the union's name field only for a named type.
        unsafe {
            for i in 0..self.view.type_param_count.max(0) as usize {
                let param = *self.view.type_param_names.add(i);
                if name(param) == Some(bare) {
                    let arg = *self.view.type_param_args.add(i);
                    if !arg.is_null() && (*arg).kind == TYPE_NAMED {
                        return Some((*arg).data.name);
                    }
                }
            }
        }
        None
    }

    fn short_types<F: FnMut(TypeCandidate)>(&self, short: &CStr, mut visit: F) {
        // SAFETY: The file context lends its registry to the resolver.
        unsafe {
            visit_short_types(self.view.registry, short, |row| {
                visit(row);
                true
            })
        }
    }

    fn declared_namespace(&self, bare: &CStr, depth: c_int) -> Name {
        if self.view.registry.is_null() || bare.is_empty() {
            return ptr::null();
        }
        let (dot, short) = name_parts(bare);
        if short.is_empty() {
            return ptr::null();
        }
        // SAFETY: The prefix is part of `bare` and the arena owns the copy.
        let qualifier = dot.map_or(ptr::null(), |end| unsafe {
            cbm_arena_strndup(self.view.arena, bare.as_ptr(), end)
        });

        // Each namespace with its level. The usings of one place share a level.
        let mut visible = [(0, ptr::null()); VISIBLE_NAMESPACE_LIMIT];
        let mut count = 0;
        let mut append = |level: usize, namespace| {
            if let Some(slot) = visible.get_mut(count) {
                *slot = (level, namespace);
                count += 1;
            }
        };
        let mut level = 0;
        for ns in self.enclosing_namespaces().take(VISIBLE_NAMESPACE_LIMIT) {
            let namespace = if qualifier.is_null() {
                ns.as_ptr()
            } else {
                self.join(ns.as_ptr(), qualifier)
            };
            append(level, namespace);
            level += 1;
        }
        if qualifier.is_null() {
            // Namespace-body usings precede the global namespace. Usings
            // declared in the compilation unit follow it.
            for in_namespace in [true, false] {
                if !in_namespace {
                    append(level + 1, c"".as_ptr());
                    level += 2;
                }
                for using in self.usings {
                    if using.kind == USING_NAMESPACE
                        && using.in_namespace == in_namespace
                        && unsafe { name(using.target) }
                            .is_some_and(|ns| !ns.is_empty())
                    {
                        append(level, using.target);
                    }
                }
            }
        } else {
            append(level, qualifier);
        }
        if count == 0 {
            return ptr::null();
        }

        // By level, distance from the file, and place among the namespaces.
        type Key = (usize, Reverse<(usize, usize)>, usize);
        let mut best: Option<(Key, TypeCandidate)> = None;
        let mut undecided = false;
        self.short_types(short, |candidate| {
            // SAFETY: The registry keeps the candidate names live.
            unsafe {
                if candidate.namespace.is_null()
                    || name(candidate.short) != Some(short)
                {
                    return;
                }
                let namespace = CStr::from_ptr(candidate.namespace);
                let Some(rank) = visible[..count]
                    .iter()
                    .position(|&(_, visible)| name(visible) == Some(namespace))
                else {
                    return;
                };
                let level = visible[rank].0;
                if best.is_some_and(|(key, _)| level > key.0)
                    || !self.takes_type_args(candidate.type_param_count)
                {
                    return;
                }
                // Several projects can declare one full name. The file means
                // the declaration of its own project, which is the nearest.
                let qualified = name(candidate.qualified).unwrap_or(c"");
                let far = Reverse(self.view.nearness(&candidate));
                let key = (level, far, rank);
                let Some((best_key, row)) = best else {
                    best = Some((key, candidate));
                    return;
                };
                let previous = name(row.qualified).unwrap_or(c"");
                if key < best_key {
                    best = Some((key, candidate));
                    undecided = false;
                } else if key == best_key && qualified != previous {
                    undecided |= !row.is_same_type(&candidate);
                    // The registry has the order in which the file system
                    // lists the files.
                    if qualified < previous {
                        best = Some((key, candidate));
                    }
                }
            }
        });
        if let Some((_, best)) = best {
            self.undecided.set(undecided);
            return best.qualified;
        }

        // A qualified reference can name a nested type instead of a
        // top-level declaration. Bound recursion also covers cyclic aliases.
        if !qualifier.is_null() && depth < QUALIFIER_DEPTH_LIMIT {
            // SAFETY: The qualifier was copied into this file's arena above.
            let owner = unsafe {
                let qualifier = CStr::from_ptr(qualifier);
                // A search without aliases stays one for the qualifier.
                let names = Self {
                    usings: self.usings,
                    ..Self::new(self.ctx, self.view, qualifier)
                };
                names.resolve(qualifier, depth + 1)
            };
            if !owner.is_null() {
                let nested = self.join(owner, short.as_ptr());
                if self.registered(nested) {
                    return nested;
                }
            }
        }
        ptr::null()
    }

    /// Whether the file can see the type in a way that the lookup of visible names
    /// does not follow. Only a type that it surely cannot see is a guess.
    fn can_be_in_sight(&self, row: &TypeCandidate, bare: &CStr) -> bool {
        // `args.Outcome` can be a property, and its type needs no using.
        if bare.to_bytes().contains(&b'.') {
            return true;
        }
        // SAFETY: The registry keeps the namespace live.
        let namespace = unsafe { name(row.namespace) };
        // A nested type has none here. A derived class sees those of its parents.
        let Some(namespace) = namespace.filter(|name| !name.is_empty()) else {
            return true;
        };
        // In `namespace Shop.Kit`, `using Inner;` can mean `Shop.Kit.Inner`.
        self.usings.iter().any(|using| {
            // SAFETY: The file context keeps the names of its usings live.
            let target = unsafe { name(using.target) };
            let outer = target.and_then(|target| {
                namespace
                    .to_bytes()
                    .strip_suffix(target.to_bytes())?
                    .strip_suffix(b".")
            });
            outer.is_some_and(|outer| {
                self.enclosing_namespaces()
                    .any(|enclosing| enclosing.to_bytes() == outer)
            })
        })
    }

    fn short_name_fallback(&self, bare: &CStr) -> Option<Name> {
        let (_, short) = name_parts(bare);
        if short.is_empty() {
            return None;
        }
        // SAFETY: The context arena owns the dotted namespace string.
        let namespace = unsafe { name(self.namespace()) }.unwrap_or(c"");
        // `Box<int>` is a poor guess for a type `Box` without parameters.
        let type_args = self.type_args.get();
        let mut best: Option<((bool, usize), TypeCandidate)> = None;
        self.short_types(short, |candidate| {
            // SAFETY: The registry owns all non-null candidate names.
            if unsafe { name(candidate.short) } != Some(short) {
                return;
            }
            let qualified = unsafe { name(candidate.qualified) }.unwrap_or(c"");
            let near = namespace
                .to_bytes()
                .iter()
                .zip(qualified.to_bytes())
                .take_while(|(ns, qn)| *ns == *qn)
                .filter(|(ns, _)| **ns == b'.')
                .count();
            let score = (type_args == Some(candidate.type_param_count), near);
            // The native fallback breaks score ties on the index in the
            // candidate's own registry, including across overlay links.
            if best.is_none_or(|(previous, row)| {
                score > previous
                    || (score == previous && candidate.index < row.index)
            }) {
                best = Some((score, candidate));
            }
        });
        let (_, row) = best?;
        // The built-in types of the library have no file. The SDK's own global
        // usings, which no project file shows, often lead to them.
        if !row.file_path.is_null() && !self.can_be_in_sight(&row, bare) {
            // SAFETY: The registry keeps the name for as long as the context.
            unsafe { cbm_cs_note_guessed_type(self.ctx, row.qualified) };
        }
        Some(row.qualified)
    }

    /// The name without `global::` and type arguments.
    fn bare(&self, raw: &CStr) -> Option<&CStr> {
        // SAFETY: Both helpers return strings owned by the file arena.
        unsafe {
            let normalized = name(normalize(self.view.arena, raw))?;
            Some(
                name(strip_generics(self.view.arena, normalized))
                    .unwrap_or(normalized),
            )
        }
    }

    fn resolve(&self, raw: &CStr, depth: c_int) -> Name {
        if raw.is_empty() {
            return ptr::null();
        }
        let Some(bare) = self.bare(raw) else {
            return ptr::null();
        };
        let visible = self.resolve_visible(bare, depth);
        if !visible.is_null() {
            return visible;
        }
        self.short_name_fallback(bare).unwrap_or(bare.as_ptr())
    }

    /// The type that the file's scopes and usings lead to, or null when only a
    /// guess by short name is left. A type with another number of type
    /// parameters counts only when none fits.
    fn resolve_visible(&self, bare: &CStr, depth: c_int) -> Name {
        self.passed_over.set(false);
        let fitting = self.search_scopes(bare, depth);
        if !fitting.is_null() || !self.passed_over.get() {
            return fitting;
        }
        let type_args = self.type_args.take();
        let any = self.search_scopes(bare, depth);
        self.type_args.set(type_args);
        any
    }

    fn search_scopes(&self, bare: &CStr, depth: c_int) -> Name {
        let builtin = predefined(bare);
        if !builtin.is_null() {
            return builtin;
        }
        if let Some(param) = self.type_param(bare) {
            return param;
        }
        if self.registered(bare.as_ptr()) {
            return bare.as_ptr();
        }
        if !self.view.enclosing_class.is_null() {
            let nested = self.join(self.view.enclosing_class, bare.as_ptr());
            if self.registered(nested) {
                return nested;
            }
        }
        for ns in self.enclosing_namespaces() {
            let candidate = self.join(ns.as_ptr(), bare.as_ptr());
            if self.registered(candidate) {
                return candidate;
            }
        }
        if unsafe { name(self.view.module) }
            .is_some_and(|module| !module.is_empty())
        {
            let local = self.join(self.view.module, bare.as_ptr());
            if self.registered(local) {
                return local;
            }
        }
        for using in self
            .usings
            .iter()
            .filter(|using| using.kind == USING_NAMESPACE)
        {
            let imported = self.join(using.target, bare.as_ptr());
            if self.registered(imported) {
                return imported;
            }
        }
        for using in self.usings.iter().filter(|using| using.kind == USING_ALIAS)
        {
            // SAFETY: The file context owns the alias and target strings.
            let Some(alias) = (unsafe { name(using.local) }) else {
                continue;
            };
            let Some(suffix) = bare.to_bytes().strip_prefix(alias.to_bytes())
            else {
                continue;
            };
            if !suffix.is_empty() && suffix[0] != b'.' {
                continue;
            }
            let target = unsafe { name(using.target) };
            let target_bare = target.and_then(|target| unsafe {
                name(strip_generics(self.view.arena, target))
            });
            if suffix.is_empty() {
                if let Some(target) = target
                    && self.type_args.get().is_some()
                {
                    self.type_args.set(Some(type_arg_count(target)));
                }
                if let Some(target_bare) = target_bare {
                    if self.registered(target_bare.as_ptr()) {
                        return target_bare.as_ptr();
                    }
                    let declared = self.declared_namespace(target_bare, depth);
                    if !declared.is_null() {
                        return declared;
                    }
                }
                // The next search accepts any number of type parameters.
                if self.passed_over.get() && self.type_args.get().is_some() {
                    return ptr::null();
                }
                return unsafe {
                    cbm_arena_strdup(self.view.arena, using.target)
                };
            }
            let target_base = target_bare.map_or(using.target, CStr::as_ptr);
            // SAFETY: The matched prefix puts the offset at the dot in the
            // full NUL-terminated `bare` string.
            let candidate = unsafe {
                cbm_arena_sprintf(
                    self.view.arena,
                    c"%s%s".as_ptr(),
                    target_base,
                    bare.as_ptr().add(alias.count_bytes()),
                )
            };
            if self.registered(candidate) {
                return candidate;
            }
        }

        self.declared_namespace(bare, depth)
    }
}

/// Whether the file's scopes and usings lead to the one type that `raw` names.
/// When they do not, `cbm_cs_resolve_type_name` picks any class with that short
/// name, or one of several with the same full name.
pub(crate) unsafe fn type_name_is_visible(
    ctx: *mut CSharpContext,
    raw: Name,
) -> bool {
    // SAFETY: The caller lends the live file context and a raw name or null.
    unsafe {
        let Some(raw) = name(raw).filter(|raw| !raw.is_empty()) else {
            return false;
        };
        let view = cbm_cs_name_view(ctx);
        let names = TypeNames::new(ctx, &view, raw);
        names.bare(raw).is_some_and(|bare| {
            !names.resolve_visible(bare, view.qualifier_depth).is_null()
                && !names.undecided.get()
        })
    }
}

/// The declaration that `raw` names in the list of parents of type `own`, or
/// `None` when it leads to no type of the project or to several.
pub(crate) unsafe fn resolve_parent(
    ctx: *mut CSharpContext,
    own: &CStr,
    raw: &CStr,
) -> Option<Name> {
    // SAFETY: The caller lends the live context and both names.
    unsafe {
        let view = cbm_cs_name_view(ctx);
        let names = TypeNames::new(ctx, &view, raw);
        let mut bare = names.bare(raw)?;
        // `Box<T> : Box` is left to the method lookup, which knows that a
        // constructor is not inherited.
        if name_parts(bare).1 == name_parts(own).1 {
            return None;
        }
        // The namespace of the type comes first. After it, C# goes outwards
        // scope by scope, and the search below does not follow that order for
        // aliases and for usings inside a namespace. When another scope could
        // go first, the parent stays unresolved.
        let text = bare.to_bytes();
        let first = text.split(|&byte| byte == b'.').next().unwrap_or(text);
        let first_name =
            name(cbm_arena_strndup(view.arena, bare.as_ptr(), first.len()))?;
        let alias = names.usings.iter().find(|using| {
            using.kind == USING_ALIAS
                && name(using.local).map(CStr::to_bytes) == Some(first)
        });
        let declares = |namespace: &CStr| {
            let mut found = false;
            visit_short_types(view.registry, first_name, |row| {
                found = name(row.short) == Some(first_name)
                    && name(row.namespace) == Some(namespace);
                !found
            });
            found
        };
        let mut enclosing = names.enclosing_namespaces();
        let own_namespace = enclosing.next().is_some_and(declares);
        if !own_namespace {
            let imported = |inside: bool| {
                names.usings.iter().filter(move |using| {
                    using.kind == USING_NAMESPACE
                        && using.in_namespace == inside
                        && name(using.target).is_some_and(declares)
                })
            };
            let inside = imported(true).count();
            let outer = enclosing.any(declares)
                || view.namespace_count > 0 && declares(c"");
            // An alias goes before the namespaces that the file imports.
            let unclear = if alias.is_some() {
                inside > 0 || outer
            } else {
                inside > 1
                    || inside == 1 && (outer || imported(false).count() > 0)
            };
            if unclear {
                return None;
            }
            if let Some(alias) = alias {
                let target = names.bare(name(alias.target)?)?;
                let rest = bare.as_ptr().add(first.len());
                bare = name(cbm_arena_sprintf(
                    view.arena,
                    c"%s%s".as_ptr(),
                    target.as_ptr(),
                    rest,
                ))?;
            }
        }

        let mut scopes = TypeNames::new(ctx, &view, raw);
        // The list is stored without type arguments.
        scopes.type_args.set(None);
        if own_namespace {
            // The search tries aliases before the namespace of the type.
            scopes.usings = &[];
        }
        let found = scopes.search_scopes(bare, view.qualifier_depth);
        let row = cbm_registry_lookup_type(view.registry, name(found)?.as_ptr());
        if row.is_null() || scopes.undecided.get() {
            return None;
        }
        // `Base` and `Base<T>` can both be meant.
        let row = cbm_cs_type_candidate(row, -1);
        let mut namesake = false;
        visit_short_types(view.registry, name(row.short)?, |other| {
            namesake = name(other.short) == name(row.short)
                && name(other.namespace) == name(row.namespace)
                && !row.namespace.is_null()
                && other.type_param_count != row.type_param_count;
            !namesake
        });
        (!namesake).then_some(row.qualified)
    }
}

/// Whether another type with the full name of `qualified` is as near to the file
/// and has the method too.
pub(crate) unsafe fn equal_copy_has_method(
    ctx: *mut CSharpContext,
    qualified: Name,
    method: Name,
) -> bool {
    // SAFETY: The registry owns the rows, and the context and name are live.
    unsafe {
        let view = cbm_cs_name_view(ctx);
        let row = cbm_registry_lookup_type(view.registry, qualified);
        if row.is_null() {
            return false;
        }
        let row = cbm_cs_type_candidate(row, -1);
        let (Some(own), Some(short), Some(namespace)) = (
            name(row.qualified),
            name(row.short),
            name(row.namespace).filter(|namespace| !namespace.is_empty()),
        ) else {
            return false;
        };
        let near = view.nearness(&row);
        let mut found = false;
        visit_short_types(view.registry, short, |candidate| {
            found = name(candidate.short) == Some(short)
                && name(candidate.namespace) == Some(namespace)
                && candidate.type_param_count == row.type_param_count
                && name(candidate.qualified) != Some(own)
                && view.nearness(&candidate) == near
                && !row.is_same_type(&candidate)
                && !cbm_registry_lookup_method(
                    view.registry,
                    candidate.qualified,
                    method,
                )
                .is_null();
            !found
        });
        found
    }
}

/// C lends the file context, its arena, and any non-null raw name.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_cs_resolve_type_name(
    ctx: *mut CSharpContext,
    raw: Name,
) -> Name {
    // SAFETY: Both the context and its counted using array live for the call.
    unsafe {
        let Some(raw) = name(raw).filter(|raw| !raw.is_empty()) else {
            return ptr::null();
        };
        let view = cbm_cs_name_view(ctx);
        TypeNames::new(ctx, &view, raw).resolve(raw, view.qualifier_depth)
    }
}

/// C lends the arena and any non-null raw name.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_cs_normalize_name(
    arena: *mut Arena,
    raw: Name,
) -> *mut c_char {
    unsafe { name(raw) }.map_or(ptr::null_mut(), |raw| normalize(arena, raw))
}

/// C lends the arena and any non-null name.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_cs_strip_generic_args(
    arena: *mut Arena,
    raw: Name,
) -> *mut c_char {
    unsafe { name(raw) }
        .map_or(ptr::null_mut(), |raw| strip_generics(arena, raw))
}

/// C lends any non-null name. Predefined aliases have static storage.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_cs_predefined_alias(raw: Name) -> Name {
    unsafe { name(raw) }.map_or(ptr::null(), predefined)
}

#[cfg(test)]
mod tests {
    use super::{in_one_folder, shared_parts, type_arg_count};

    #[test]
    fn counts_the_type_arguments_of_the_name_that_is_kept() {
        for (raw, count) in [
            (c"Box", 0),
            (c"Box<int>", 1),
            (c"Box<,>", 2),
            (c"Box<int, Map<string, int>>?", 2),
            (c"Box<(int, int)>", 1),
            (c"Map<K, V>.Entry", 2),
            (c"Shop.Map<K, V>.Entry<T>", 2),
            (c"Box<int>[]", 1),
        ] {
            assert_eq!(type_arg_count(raw), count, "{raw:?}");
        }
    }

    #[test]
    fn one_folder_is_not_two_projects() {
        assert!(in_one_folder(c"src/Sink.Unix.cs", c"src/Sink.Mutex.cs"));
        assert!(in_one_folder(c"Clock.cs", c"Clock.Net6.cs"));
        assert!(!in_one_folder(c"test/P1/Sink.cs", c"test/P2/Sink.cs"));
        assert!(!in_one_folder(c"src/Sink.cs", c"src/old/Sink.cs"));
        assert!(!in_one_folder(
            c"src/Lib/Core/Gears.cs",
            c"src/Lib.Core/Gear.cs"
        ));
    }

    #[test]
    fn counts_shared_leading_parts_and_not_letters() {
        assert_eq!(shared_parts(c"app.test.One", c"app.test.Two", b'.'), 2);
        assert_eq!(shared_parts(c"app.tests", c"app.test", b'.'), 1);
        assert_eq!(shared_parts(c"", c"app", b'.'), 0);
        assert_eq!(shared_parts(c"Lib/A.cs", c"Lib/B.cs", b'/'), 1);
        assert_eq!(shared_parts(c"Lib/A.cs", c"Lib.Core/A.cs", b'/'), 0);
    }
}
