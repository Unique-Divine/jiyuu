//! Resolve Kotlin class and function names against imports and registry rows.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;

use crate::go_eval::native::Type;
use crate::kotlin_bare_call::{
    cbm_kotlin_bare_signature_return, cbm_kotlin_emit_bare_call,
};
use crate::kotlin_constructors::KnownArguments;
use crate::kotlin_expression_nodes::{kotlin_lookup_method, kt_type_qn_of};
use crate::kotlin_member_lookup::{ancestors, knows_ancestors, overload_for};
use crate::kotlin_trailing_lambda::argument_count;
use crate::kotlin_type_node::KotlinContext;
use crate::native_hash_table::{HashTable, cbm_ht_count, cbm_ht_get};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, TypeRegistry, cbm_arena_strdup, cbm_arena_strndup,
    cbm_registry_lookup_func, cbm_registry_lookup_method,
    cbm_registry_lookup_method_by_args, cbm_registry_lookup_type,
};
use crate::registry_overloads::{
    cbm_registry_fallback, cbm_registry_visit_overloads,
};

const UNKNOWN: c_int = 0;
const TYPE: c_int = 1;
const FUNCTION: c_int = 2;
const WILDCARD: c_int = 4;

#[repr(C)]
struct NameContext {
    arena: *mut Arena,
    registry: *const TypeRegistry,
    package: *const c_char,
    locals: *const *const c_char,
    targets: *const *const c_char,
    kinds: *const c_int,
    count: c_int,
    cross_type_short: *const HashTable,
    module: *const c_char,
    project: *const c_char,
    nested_types: *const HashTable,
    enclosing_class: *const c_char,
}

#[repr(C)]
pub(crate) struct FunctionName {
    qualified: *const c_char,
    short: *const c_char,
    pub(crate) receiver: *const c_char,
    pub(crate) extension_of: *const c_char,
    function: *const RegisteredFunc,
    nested: bool,
}

#[repr(C)]
struct RegistryFunctions {
    count: c_int,
    fallback: *const TypeRegistry,
}

unsafe extern "C" {
    fn cbm_kotlin_name_context(ctx: *const KotlinContext) -> NameContext;
    pub(crate) fn cbm_kotlin_function_takes(
        row: *const RegisteredFunc,
        arguments: c_int,
    ) -> bool;
    fn cbm_kotlin_member_takes(
        row: *const RegisteredFunc,
        arguments: c_int,
    ) -> bool;
    fn cbm_kotlin_type_is_nested(
        registry: *const TypeRegistry,
        qn: *const c_char,
    ) -> bool;
    fn cbm_kotlin_registry_functions(
        registry: *const TypeRegistry,
    ) -> RegistryFunctions;
    fn cbm_kotlin_registry_function(
        registry: *const TypeRegistry,
        row: c_int,
    ) -> FunctionName;
    pub(crate) fn cbm_kotlin_function_name(
        row: *const RegisteredFunc,
    ) -> FunctionName;
    fn cbm_kotlin_default_import_packages(
        count: &mut c_int,
    ) -> *const *const c_char;
    fn kt_import_first(ctx: *mut KotlinContext, name: *const c_char) -> c_int;
    fn kt_import_next(
        ctx: *const KotlinContext,
        name: *const c_char,
        row: c_int,
    ) -> c_int;
}

#[derive(Clone, Copy)]
enum Kind {
    Class,
    Function,
}

/// # Safety
/// The context is live, and the registry lives as long as it does.
pub(crate) unsafe fn registry(ctx: *const KotlinContext) -> *const TypeRegistry {
    // SAFETY: The caller lends the context.
    unsafe { cbm_kotlin_name_context(ctx).registry }
}

impl FunctionName {
    /// Whether a row with a receiver is a top-level extension of the file itself.
    unsafe fn is_extension(&self) -> bool {
        // SAFETY: The registry owns both names, and the caller checked the receiver.
        unsafe {
            !self.qualified.is_null()
                && CStr::from_ptr(self.qualified)
                    .to_bytes()
                    .strip_prefix(CStr::from_ptr(self.receiver).to_bytes())
                    .is_none_or(|rest| !rest.starts_with(b"."))
        }
    }

    /// Whether another file can call this row by its bare name with this many
    /// arguments. Without a call, any number fits.
    unsafe fn takes(&self, arguments: Option<c_int>) -> bool {
        // SAFETY: The registry keeps the row alive.
        !self.nested
            && arguments.is_none_or(|count| unsafe {
                cbm_kotlin_function_takes(self.function, count)
            })
    }
}

impl NameContext {
    // The context lends a live registry and an arena that owns generated names.
    unsafe fn join(&self, package: *const c_char, name: &CStr) -> *const c_char {
        unsafe {
            crate::kotlin_member_lookup::kt_join_dot(
                self.arena.cast(),
                package,
                name.as_ptr(),
            )
        }
    }

    unsafe fn is_registered(&self, qn: *const c_char, kind: Kind) -> bool {
        unsafe {
            match kind {
                Kind::Class => {
                    !cbm_registry_lookup_type(self.registry, qn).is_null()
                        || (!self.nested_types.is_null()
                            && !cbm_ht_get(self.nested_types, qn).is_null())
                }
                Kind::Function => {
                    !cbm_registry_lookup_func(self.registry, qn).is_null()
                }
            }
        }
    }

    /// A class of this name inside one of the classes around the current place.
    unsafe fn nested_type(&self, name: &CStr) -> Option<*const c_char> {
        // SAFETY: The context keeps the table and its names alive.
        unsafe {
            if self.enclosing_class.is_null()
                || self.nested_types.is_null()
                || cbm_ht_count(self.nested_types) == 0
            {
                return None;
            }
            let package = if self.package.is_null() {
                b""
            } else {
                CStr::from_ptr(self.package).to_bytes()
            };
            let class = CStr::from_ptr(self.enclosing_class).to_bytes();
            from_inside_out(class, package, name.to_bytes(), |qn| {
                let qn = CString::new(qn).ok()?;
                let found = cbm_ht_get(self.nested_types, qn.as_ptr());
                (!found.is_null()).then_some(found.cast_const().cast())
            })
        }
    }

    unsafe fn imported_name(
        &self,
        ctx: *mut KotlinContext,
        name: &CStr,
        kind: Kind,
    ) -> Option<*const c_char> {
        // SAFETY: The shared import index returns rows from the live context.
        // Looking up a name may allocate index storage without changing the rows.
        unsafe {
            let mut row = kt_import_first(ctx, name.as_ptr());
            while row >= 0 {
                let index = row as usize;
                let local = *self.locals.add(index);
                let target = *self.targets.add(index);
                let import_kind = *self.kinds.add(index);
                if !local.is_null() && CStr::from_ptr(local) == name {
                    match kind {
                        Kind::Class if matches!(import_kind, TYPE | UNKNOWN) => {
                            return Some(target);
                        }
                        Kind::Function
                            if matches!(import_kind, FUNCTION | UNKNOWN)
                                && !target.is_null()
                                && !self.registry.is_null() =>
                        {
                            if let Some(qn) = self.top_level_qn(target) {
                                return Some(qn);
                            }
                            if let Some(qn) =
                                self.top_level_qn(self.join(target, name))
                            {
                                return Some(qn);
                            }
                            if let Some(qn) = self.member_qn(target) {
                                return Some(qn);
                            }
                        }
                        _ => {}
                    }
                }
                row = kt_import_next(ctx, name.as_ptr(), row);
            }
        }
        None
    }

    /// The method `check` of the object `K` for `import a.K.check`. Without
    /// one that takes this many arguments, the name means something else.
    unsafe fn imported_method(
        &self,
        ctx: *mut KotlinContext,
        name: &CStr,
        arguments: Option<c_int>,
    ) -> Option<*const c_char> {
        // SAFETY: The import rows and the registry live as long as the context.
        unsafe {
            let mut row = kt_import_first(ctx, name.as_ptr());
            while row >= 0 {
                let target = *self.targets.add(row as usize);
                if matches!(*self.kinds.add(row as usize), FUNCTION | UNKNOWN)
                    && !target.is_null()
                    && let path = CStr::from_ptr(target).to_bytes()
                    && let Some(dot) = path.iter().rposition(|&b| b == b'.')
                {
                    let object = cbm_arena_strndup(self.arena, target, dot);
                    let method = target.add(dot + 1);
                    let first = cbm_registry_lookup_method(
                        self.registry,
                        object,
                        method,
                    );
                    let overload = cbm_registry_lookup_method_by_args(
                        self.registry,
                        object,
                        method,
                        arguments.unwrap_or(-1),
                    );
                    let found = [first, overload].into_iter().find(|&row| {
                        !row.is_null()
                            && arguments.is_none_or(|count| {
                                cbm_kotlin_function_takes(row, count)
                            })
                    });
                    if let Some(function) = found {
                        return Some(
                            cbm_kotlin_function_name(function).qualified,
                        );
                    }
                }
                row = kt_import_next(ctx, name.as_ptr(), row);
            }
        }
        None
    }

    /// The graph name of a member of an object that parsed as an expression:
    /// `a.K.check` is `a.check` there.
    unsafe fn member_qn(&self, target: *const c_char) -> Option<*const c_char> {
        // SAFETY: The import target is a C string and the registry is live.
        unsafe {
            let path = CStr::from_ptr(target).to_bytes();
            let mut parts = path.rsplitn(3, |&byte| byte == b'.');
            let (name, _object, package) =
                (parts.next()?, parts.next()?, parts.next()?);
            let package = cbm_arena_strndup(
                self.arena,
                package.as_ptr().cast(),
                package.len(),
            );
            let start = path.len() - name.len();
            let qn = self.join(package, CStr::from_ptr(target.add(start)));
            let function = cbm_registry_lookup_func(self.registry, qn);
            (!function.is_null() && cbm_kotlin_function_name(function).nested)
                .then_some(qn)
        }
    }

    unsafe fn top_level_qn(&self, qn: *const c_char) -> Option<*const c_char> {
        unsafe {
            let function = cbm_registry_lookup_func(self.registry, qn);
            if function.is_null() {
                return None;
            }
            let row = cbm_kotlin_function_name(function);
            (row.receiver.is_null() && !row.qualified.is_null())
                .then_some(row.qualified)
        }
    }

    /// The declaration that a star import brings in, or else the library's. A star
    /// import of a package gives only its top-level names, and one of a class gives
    /// the classes in it.
    unsafe fn wildcard_or_default(
        &self,
        name: &CStr,
        kind: Kind,
        arguments: Option<c_int>,
    ) -> *const c_char {
        // SAFETY: The caller lends live import rows.
        unsafe {
            for package in self.wildcards() {
                let candidate = self.join(package, name);
                let visible = match kind {
                    Kind::Class => {
                        self.is_registered(candidate, kind)
                            && (!cbm_kotlin_type_is_nested(
                                self.registry,
                                candidate,
                            ) || self.is_registered(package, kind))
                    }
                    Kind::Function => self
                        .named(name, candidate, |row| row.takes(arguments))
                        .is_some(),
                };
                if visible {
                    return candidate;
                }
            }
            self.library_name(name, kind)
        }
    }

    /// Whether the file imports this name from outside of the project. Kotlin then
    /// takes that one before any name from a package or a star import.
    unsafe fn imports_external(
        &self,
        ctx: *mut KotlinContext,
        name: &CStr,
    ) -> bool {
        // SAFETY: The import rows and the registry live as long as the context.
        unsafe {
            let mut row = kt_import_first(ctx, name.as_ptr());
            while row >= 0 {
                let target = *self.targets.add(row as usize);
                if !target.is_null() {
                    let path = CStr::from_ptr(target).to_bytes();
                    let owner = path
                        .iter()
                        .rposition(|&byte| byte == b'.')
                        .map(|dot| cbm_arena_strndup(self.arena, target, dot));
                    if !self.is_registered(target, Kind::Class)
                        && !self.is_registered(target, Kind::Function)
                        && !owner.is_some_and(|owner| {
                            self.is_registered(owner, Kind::Class)
                        })
                    {
                        return true;
                    }
                }
                row = kt_import_next(ctx, name.as_ptr(), row);
            }
            false
        }
    }

    /// The library's declaration that every Kotlin file sees by this name.
    unsafe fn library_name(&self, name: &CStr, kind: Kind) -> *const c_char {
        // SAFETY: The curated default import list is static and the native
        // accessor supplies its length.
        unsafe {
            let mut count = 0;
            let packages = cbm_kotlin_default_import_packages(&mut count);
            for index in 0..count.max(0) as usize {
                let candidate = self.join(*packages.add(index), name);
                if self.is_registered(candidate, kind) {
                    return candidate;
                }
            }
        }
        ptr::null()
    }

    /// The top-level functions that the file imports by this name.
    unsafe fn imported_functions(
        &self,
        ctx: *mut KotlinContext,
        name: &CStr,
    ) -> Vec<*const c_char> {
        let mut found = Vec::new();
        // SAFETY: The import rows and the registry live as long as the context.
        unsafe {
            let mut row = kt_import_first(ctx, name.as_ptr());
            while row >= 0 {
                let target = *self.targets.add(row as usize);
                if matches!(*self.kinds.add(row as usize), FUNCTION | UNKNOWN)
                    && !target.is_null()
                {
                    found.extend(self.top_level_qn(target));
                }
                row = kt_import_next(ctx, name.as_ptr(), row);
            }
        }
        found
    }

    /// Whether a top-level function with this full name has a row that `accept` takes.
    unsafe fn has_row(
        &self,
        qn: *const c_char,
        accept: impl Fn(&FunctionName) -> bool,
    ) -> bool {
        // SAFETY: The name is a live C string, and its last part ends with it.
        unsafe {
            let bytes = CStr::from_ptr(qn).to_bytes();
            let start = bytes
                .iter()
                .rposition(|&b| b == b'.')
                .map_or(0, |dot| dot + 1);
            self.named(CStr::from_ptr(qn.add(start)), qn, accept)
                .is_some()
        }
    }

    /// Whether a class in the registry has a method with this name that takes the
    /// arguments. A top-level extension of this file has a receiver here too, but its full
    /// name does not start with it.
    unsafe fn has_method(&self, name: &CStr, arguments: Option<c_int>) -> bool {
        let mut registry = self.registry;
        // SAFETY: The caller keeps the registry chain and function strings live.
        unsafe {
            while !registry.is_null() {
                let rows = cbm_kotlin_registry_functions(registry);
                if (0..rows.count).any(|index| {
                    let row = cbm_kotlin_registry_function(registry, index);
                    !row.receiver.is_null()
                        && !row.short.is_null()
                        && CStr::from_ptr(row.short) == name
                        && !row.is_extension()
                        && arguments.is_none_or(|count| {
                            cbm_kotlin_function_takes(row.function, count)
                        })
                }) {
                    return true;
                }
                registry = rows.fallback;
            }
        }
        false
    }

    /// Whether the file itself declares a top-level extension with this full name.
    unsafe fn declares_extension(&self, qn: *const c_char) -> bool {
        // SAFETY: The caller keeps the registry and function strings live. Its first part
        // holds the file's own rows.
        unsafe {
            (0..cbm_kotlin_registry_functions(self.registry).count).any(
                |index| {
                    let row = cbm_kotlin_registry_function(self.registry, index);
                    !row.receiver.is_null()
                        && !row.qualified.is_null()
                        && CStr::from_ptr(row.qualified) == CStr::from_ptr(qn)
                        && row.is_extension()
                },
            )
        }
    }

    /// The only top-level function with this name that `accept` takes.
    unsafe fn sole_function(
        &self,
        name: &CStr,
        accept: impl Fn(&FunctionName, &CStr) -> bool,
    ) -> Option<FunctionName> {
        let mut registry = self.registry;
        let mut only: Option<FunctionName> = None;
        // SAFETY: The caller keeps the registry chain and function strings live.
        unsafe {
            while !registry.is_null() {
                let rows = cbm_kotlin_registry_functions(registry);
                for index in 0..rows.count {
                    let row = cbm_kotlin_registry_function(registry, index);
                    if row.short.is_null()
                        || row.qualified.is_null()
                        || !row.receiver.is_null()
                    {
                        continue;
                    }
                    if CStr::from_ptr(row.short) != name {
                        continue;
                    }
                    let qn = CStr::from_ptr(row.qualified);
                    if !accept(&row, qn) {
                        continue;
                    }
                    match &only {
                        Some(previous)
                            if CStr::from_ptr(previous.qualified) != qn =>
                        {
                            return None;
                        }
                        Some(_) => {}
                        None => only = Some(row),
                    }
                }
                registry = rows.fallback;
            }
        }
        only
    }

    /// A function with this qualified name that fits. Overloads share one, so
    /// every row with it counts.
    unsafe fn named(
        &self,
        name: &CStr,
        qn: *const c_char,
        fits: impl Fn(&FunctionName) -> bool,
    ) -> Option<FunctionName> {
        // SAFETY: The registry and both names are live.
        unsafe {
            if !self.is_registered(qn, Kind::Function) {
                return None;
            }
            let wanted = CStr::from_ptr(qn);
            self.sole_function(name, |row, qn| qn == wanted && fits(row))
        }
    }

    unsafe fn copy_name(&self, row: Option<FunctionName>) -> *const c_char {
        // SAFETY: The row's name and the arena are live.
        row.map_or(ptr::null(), |row| unsafe {
            cbm_arena_strdup(self.arena, row.qualified)
        })
    }

    /// The packages that the file imports with a star.
    unsafe fn wildcards(&self) -> impl Iterator<Item = *const c_char> {
        (0..self.count.max(0) as usize).filter_map(|index| {
            // SAFETY: The caller lends live import rows.
            let (kind, target) =
                unsafe { (*self.kinds.add(index), *self.targets.add(index)) };
            (kind == WILDCARD && !target.is_null()).then_some(target)
        })
    }

    /// Whether this file and a top-level declaration are both in the default
    /// package. A file without a `package` line has its module as the package,
    /// or none. Such declarations keep their graph name, which starts with the
    /// project.
    unsafe fn shares_default_package(&self, qn: &CStr) -> bool {
        // SAFETY: The context lends NUL-terminated names or null.
        let [package, module, project] =
            [self.package, self.module, self.project].map(|text| {
                if text.is_null() {
                    b"".as_slice()
                } else {
                    unsafe { CStr::from_ptr(text) }.to_bytes()
                }
            });
        (package.is_empty() || package == module)
            && !project.is_empty()
            && qn
                .to_bytes()
                .strip_prefix(project)
                .is_some_and(|rest| rest.starts_with(b"."))
    }

    /// Like `shares_default_package`, but not for a class inside another one.
    unsafe fn is_default_class(&self, qn: &CStr, name: &CStr) -> bool {
        // SAFETY: The registry is live and the owner name stays in the arena.
        unsafe {
            self.shares_default_package(qn)
                && !cbm_kotlin_type_is_nested(self.registry, qn.as_ptr())
                && parent(qn.to_bytes(), name.to_bytes()).is_some_and(|owner| {
                    let owner = cbm_arena_strndup(
                        self.arena,
                        owner.as_ptr().cast(),
                        owner.len(),
                    );
                    !self.is_registered(owner, Kind::Class)
                })
        }
    }

    unsafe fn has_package(&self) -> bool {
        !self.package.is_null() && unsafe { *self.package != 0 }
    }
}

/// Whether the file imports this name, alias or not, from somewhere else than
/// the target.
///
/// # Safety
///
/// The context is live, and the target is a C string.
pub(crate) unsafe fn imports_other(
    ctx: *mut KotlinContext,
    name: &CStr,
    target: *const c_char,
) -> bool {
    // SAFETY: The import index returns rows from the live context.
    unsafe {
        let names = cbm_kotlin_name_context(ctx);
        let mut row = kt_import_first(ctx, name.as_ptr());
        while row >= 0 {
            let imported = *names.targets.add(row as usize);
            if !imported.is_null()
                && CStr::from_ptr(imported) != CStr::from_ptr(target)
            {
                return true;
            }
            row = kt_import_next(ctx, name.as_ptr(), row);
        }
        false
    }
}

/// Whether the project has a class of this full name. A nested class of this file
/// counts before it is registered, because a property above it can make one.
///
/// # Safety
///
/// The context is live, and the name is a C string.
pub(crate) unsafe fn is_class(
    ctx: *mut KotlinContext,
    qn: *const c_char,
) -> bool {
    // SAFETY: The caller lends the context and the name.
    unsafe { cbm_kotlin_name_context(ctx).is_registered(qn, Kind::Class) }
}

/// Look for `name` as a nested class, in the class at the place of use first and
/// then in each class around it. `find` gets the full names.
pub(crate) fn from_inside_out<T>(
    mut class: &[u8],
    package: &[u8],
    name: &[u8],
    mut find: impl FnMut(Vec<u8>) -> Option<T>,
) -> Option<T> {
    while class.len() > package.len() {
        let found = find([class, b".", name].concat());
        if found.is_some() {
            return found;
        }
        let end = class.iter().rposition(|&byte| byte == b'.').unwrap_or(0);
        class = &class[..end];
    }
    None
}

/// `shop.Cart` without its last name `Cart`.
fn parent<'a>(qn: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    qn.strip_suffix(name)?.strip_suffix(b".")
}

/// `Out.Dog` through the class that `Out` means here, if the project has it.
unsafe fn dotted_class(
    ctx: *mut KotlinContext,
    scope: &NameContext,
    name: &CStr,
) -> Option<*const c_char> {
    let bytes = name.to_bytes();
    let dot = bytes.iter().position(|&byte| byte == b'.')?;
    let first = CString::new(&bytes[..dot]).ok()?;
    let rest = CString::new(&bytes[dot + 1..]).ok()?;
    // SAFETY: The caller lends the context that the scope belongs to.
    unsafe {
        let outer = cbm_kotlin_resolve_class_name(ctx, first.as_ptr());
        if outer.is_null() {
            return None;
        }
        let class = scope.join(outer, &rest);
        scope.is_registered(class, Kind::Class).then_some(class)
    }
}

/// The class that a written name means: a nested class of the classes around,
/// then an import by name, the package, and the star imports.
///
/// # Safety
///
/// Non-null arguments are a live Kotlin context and a C string. The context
/// owns the result or lends it from the import table.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_resolve_class_name(
    ctx: *mut KotlinContext,
    name: *const c_char,
) -> *const c_char {
    if ctx.is_null() || name.is_null() {
        return ptr::null();
    }
    // SAFETY: The caller lends the context and name.
    unsafe {
        let name = CStr::from_ptr(name);
        if name.is_empty() {
            return ptr::null();
        }
        let scope = cbm_kotlin_name_context(ctx);
        if name.to_bytes().contains(&b'.') {
            return dotted_class(ctx, &scope, name).unwrap_or_else(|| {
                cbm_arena_strdup(scope.arena, name.as_ptr())
            });
        }
        if let Some(nested) = scope.nested_type(name) {
            return nested;
        }
        if let Some(imported) = scope.imported_name(ctx, name, Kind::Class) {
            return imported;
        }
        if scope.has_package() {
            let candidate = scope.join(scope.package, name);
            if scope.is_registered(candidate, Kind::Class)
                && !cbm_kotlin_type_is_nested(scope.registry, candidate)
            {
                return candidate;
            }
        }
        if scope.is_registered(name.as_ptr(), Kind::Class) {
            return cbm_arena_strdup(scope.arena, name.as_ptr());
        }
        let short = if scope.cross_type_short.is_null() {
            ptr::null()
        } else {
            cbm_ht_get(scope.cross_type_short, name.as_ptr()).cast::<c_char>()
        };
        let short = (!short.is_null() && *short != 0).then_some(short);
        let imported = scope.wildcard_or_default(name, Kind::Class, None);
        if !imported.is_null() {
            // The file's own package comes before the library.
            return short
                .filter(|&qn| scope.is_default_class(CStr::from_ptr(qn), name))
                .unwrap_or(imported);
        }
        // The only class of this name can be nested in one that the file does not see.
        // Then a function from a star import is what the name means.
        if let Some(qn) = short.filter(|&qn| {
            !cbm_kotlin_type_is_nested(scope.registry, qn)
                || scope
                    .wildcard_or_default(name, Kind::Function, None)
                    .is_null()
        }) {
            return qn;
        }
        if scope.has_package() {
            scope.join(scope.package, name)
        } else {
            cbm_arena_strdup(scope.arena, name.as_ptr())
        }
    }
}

/// # Safety
///
/// Non-null arguments are a live Kotlin context and a C string. The context
/// owns the result or lends it from the import table.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_resolve_function_name(
    ctx: *mut KotlinContext,
    name: *const c_char,
) -> *const c_char {
    if ctx.is_null() || name.is_null() {
        return ptr::null();
    }
    // SAFETY: The caller lends the context and name.
    unsafe { resolve_function(ctx, CStr::from_ptr(name), None, true) }
}

/// The function that a bare name means, in a call with this many arguments.
/// With `guess`, it can be one that the file does not see.
///
/// # Safety
///
/// The context is live. It owns the result or lends it from the import table.
pub(crate) unsafe fn resolve_function(
    ctx: *mut KotlinContext,
    name: &CStr,
    arguments: Option<c_int>,
    guess: bool,
) -> *const c_char {
    if name.is_empty() {
        return ptr::null();
    }
    // SAFETY: The caller lends the context, whose registry owns every row.
    unsafe {
        let scope = cbm_kotlin_name_context(ctx);
        if name.to_bytes().contains(&b'.') {
            return cbm_arena_strdup(scope.arena, name.as_ptr());
        }
        if let Some(imported) = scope
            .imported_name(ctx, name, Kind::Function)
            .or_else(|| scope.imported_method(ctx, name, arguments))
        {
            return imported;
        }
        if scope.imports_external(ctx, name) {
            return ptr::null();
        }
        // A function of the package that does not fit yields to the library.
        let mut misfit = ptr::null();
        if scope.has_package() {
            let candidate = scope.join(scope.package, name);
            if scope.is_registered(candidate, Kind::Function) {
                if scope
                    .named(name, candidate, |row| row.takes(arguments))
                    .is_some()
                {
                    return candidate;
                }
                misfit = candidate;
            }
        }
        if misfit.is_null() && scope.is_registered(name.as_ptr(), Kind::Function)
        {
            return cbm_arena_strdup(scope.arena, name.as_ptr());
        }
        let imported =
            scope.wildcard_or_default(name, Kind::Function, arguments);
        if !imported.is_null() {
            // The file's own package comes before the library.
            let own = scope.sole_function(name, |row, qn| {
                row.extension_of.is_null()
                    && scope.shares_default_package(qn)
                    && row.takes(arguments)
            });
            return own.map_or(imported, |row| scope.copy_name(Some(row)));
        }
        if !misfit.is_null() {
            return misfit;
        }
        // Another package's function needs an import, so this one is a guess. The pass
        // over one file knows only the functions of that file.
        scope.copy_name(scope.sole_function(name, |row, qn| {
            row.takes(None)
                && (guess
                    || scope.cross_type_short.is_null()
                    || scope.shares_default_package(qn))
        }))
    }
}

/// What `kotlin.test` declares. The registry does not know it, and test code often
/// declares helpers with the same names.
const KOTLIN_TEST: [&CStr; 16] = [
    c"assertContains",
    c"assertContentEquals",
    c"assertEquals",
    c"assertFails",
    c"assertFailsWith",
    c"assertFalse",
    c"assertIs",
    c"assertIsNot",
    c"assertNotEquals",
    c"assertNotNull",
    c"assertNotSame",
    c"assertNull",
    c"assertSame",
    c"assertTrue",
    c"expect",
    c"fail",
];

/// The objects around a call that can be its receiver without being written.
pub(crate) struct Around<'a> {
    pub(crate) known: &'a [*const c_char],
    /// Whether there can be another one, as in a lambda.
    pub(crate) other: &'a dyn Fn() -> bool,
}

/// The function that a call without a receiver means. No answer if the file sees
/// several that take the arguments, or one beside a function of a library.
///
/// # Safety
///
/// The context is live, and the names around the call are C strings or null. The
/// context owns the result or lends it from the import table.
pub(crate) unsafe fn called_function(
    ctx: *mut KotlinContext,
    name: &CStr,
    arguments: Option<c_int>,
    around: &Around<'_>,
) -> *const c_char {
    // SAFETY: The caller lends the context, whose registry owns every row.
    unsafe {
        let scope = cbm_kotlin_name_context(ctx);
        let mut visible = scope.imported_functions(ctx, name);
        let imported = !visible.is_empty();
        if !imported && kt_import_first(ctx, name.as_ptr()) >= 0 {
            // The import names a method, or something outside of the project.
            return resolve_function(ctx, name, arguments, false);
        }
        let library = if imported {
            scope.imports_external(ctx, name)
        } else {
            let own = scope
                .has_package()
                .then(|| scope.join(scope.package, name))
                .filter(|&qn| scope.has_row(qn, |row| row.takes(arguments)));
            visible = scope
                .wildcards()
                .map(|package| scope.join(package, name))
                .chain(own)
                .collect();
            // The file's own package comes before a star import of the library.
            own.is_none()
                && KOTLIN_TEST.contains(&name)
                && scope
                    .wildcards()
                    .any(|package| CStr::from_ptr(package) == c"kotlin.test")
        };
        visible.sort_by_key(|&qn| CStr::from_ptr(qn));
        visible.dedup_by_key(|qn| CStr::from_ptr(*qn));
        visible.retain(|&qn| scope.has_row(qn, |row| row.takes(arguments)));
        if visible.is_empty() && !(imported && library)
            || visible.len() == 1 && !library
        {
            return resolve_function(ctx, name, arguments, false);
        }
        visible.retain(|&qn| {
            scope.has_row(qn, |row| {
                row.takes(arguments)
                    && if row.extension_of.is_null() {
                        !library
                    } else {
                        extends_any(&scope, row, around.known)
                            || (around.other)()
                    }
            })
        });
        if visible.len() > 1 && !(around.other)() {
            // An extension of a class around the call is closer than one that fits every
            // object.
            let general = |&qn: &*const c_char| {
                scope.has_row(qn, |row| {
                    !row.extension_of.is_null() && fits_every_object(row)
                })
            };
            let closer: Vec<_> =
                visible.iter().copied().filter(|qn| !general(qn)).collect();
            if let [only] = closer[..]
                && scope.has_row(only, |row| !row.extension_of.is_null())
            {
                return only;
            }
        }
        match visible[..] {
            [only] => only,
            _ => ptr::null(),
        }
    }
}

/// Whether a top-level function has the name of this class and takes the arguments, as
/// a function `Json(..)` beside the class `Json`.
///
/// # Safety
///
/// The context is live, and the class is a C string.
pub(crate) unsafe fn is_function_like_class(
    ctx: *mut KotlinContext,
    class: *const c_char,
    arguments: Option<c_int>,
) -> bool {
    // SAFETY: The caller lends the context, whose registry owns every row.
    unsafe {
        cbm_kotlin_name_context(ctx).has_row(class, |row| {
            row.extension_of.is_null() && row.takes(arguments)
        })
    }
}

/// Whether an extension is on a type parameter, which is stored as `?`, or on `Any`.
///
/// # Safety
///
/// The row has an extension receiver, which is a live C string.
unsafe fn fits_every_object(row: &FunctionName) -> bool {
    // SAFETY: The caller lends the row.
    let written = unsafe { CStr::from_ptr(row.extension_of) }.to_bytes();
    written == b"?" || receiver_leaf(written) == b"Any"
}

/// Whether the function is an extension of this class or of a parent of it.
///
/// # Safety
///
/// The context is live, and the names are C strings or null.
pub(crate) unsafe fn is_extension_of(
    ctx: *mut KotlinContext,
    name: &CStr,
    function: *const c_char,
    class: *const c_char,
) -> bool {
    // SAFETY: The caller lends the context, whose registry owns every row.
    unsafe {
        let scope = cbm_kotlin_name_context(ctx);
        !function.is_null()
            && scope
                .named(name, function, |row| {
                    !row.extension_of.is_null()
                        && extends_any(&scope, row, &[class])
                })
                .is_some()
    }
}

/// Whether one of these classes, or a parent of it, is the one that the row extends.
unsafe fn extends_any(
    scope: &NameContext,
    row: &FunctionName,
    classes: &[*const c_char],
) -> bool {
    // SAFETY: The registry owns the row, and the classes are C strings or null.
    unsafe {
        let class = receiver_leaf(CStr::from_ptr(row.extension_of).to_bytes());
        fits_every_object(row)
            || classes.iter().filter(|qn| !qn.is_null()).any(|&qn| {
                ancestors(scope.registry, CStr::from_ptr(qn))
                    .iter()
                    .any(|own| receiver_leaf(own.to_bytes()) == class)
            })
    }
}

/// The methods of `StringBuilder`, which the registry does not know. `buildString` runs its
/// lambda on one.
const STRING_BUILDER_METHODS: [&CStr; 6] = [
    c"append",
    c"appendLine",
    c"appendRange",
    c"deleteCharAt",
    c"insert",
    c"setLength",
];

/// Library classes that a lambda often runs on, as in `buildList` or `with(text)`.
const LIBRARY_RECEIVERS: [&CStr; 4] = [
    c"kotlin.String",
    c"kotlin.collections.MutableList",
    c"kotlin.collections.MutableMap",
    c"kotlin.collections.MutableSet",
];

/// Whether a call without a receiver can mean this function. The resolver does not know the
/// object in every lambda, and a method of that object comes before an extension, imported
/// or not: `append(..)` in `buildString` is no `QueryBuilder.append`. So if a method has the
/// name too, the call stays open. The library's methods give way to an import by name, since
/// the object is not often one of those.
///
/// # Safety
///
/// The context is live, and the names are C strings or null.
pub(crate) unsafe fn needs_no_other_receiver(
    ctx: *mut KotlinContext,
    name: &CStr,
    arguments: Option<c_int>,
    function: *const c_char,
    around: &Around<'_>,
) -> bool {
    // SAFETY: The caller lends the context, whose registry owns every row.
    unsafe {
        let scope = cbm_kotlin_name_context(ctx);
        // Without a row here it is a method that an import names. The pass over one file
        // takes the file's own extensions, so this one has to give their type too.
        // An extension can share the name with a plain function that takes the arguments.
        let plain = |row: &FunctionName| {
            row.extension_of.is_null() && row.takes(arguments)
        };
        let Some(row) = scope
            .named(name, function, plain)
            .or_else(|| scope.named(name, function, |_| true))
        else {
            return true;
        };
        if scope.declares_extension(function) {
            return true;
        }
        let unknown_object = (around.other)();
        if unknown_object
            && cbm_kotlin_member_takes(row.function, arguments.unwrap_or(-1))
        {
            return false;
        }
        let fits = |row: &FunctionName| {
            row.extension_of.is_null() || extends_any(&scope, row, around.known)
        };
        // Without an unknown object, nothing here has the type of the extension. The name
        // of a method is enough then to leave the call open.
        let counted = arguments.filter(|_| unknown_object);
        if scope.named(name, function, fits).is_some() {
            return true;
        }
        // `writeInt(42)` is no `Chan.writeInt` if no object around the call is a `Chan`.
        if !unknown_object
            && around
                .known
                .iter()
                .filter(|qn| !qn.is_null())
                .all(|&qn| knows_ancestors(scope.registry, CStr::from_ptr(qn)))
        {
            return false;
        }
        scope.imported_name(ctx, name, Kind::Function).is_some()
            || !(STRING_BUILDER_METHODS.contains(&name)
                || LIBRARY_RECEIVERS.iter().any(|class| {
                    !kotlin_lookup_method(ctx, class.as_ptr(), name.as_ptr())
                        .is_null()
                })
                || scope.has_method(name, counted))
    }
}

/// Whether the project has this function, but none with this name takes the arguments.
///
/// # Safety
///
/// The context is live and the function is a C string.
pub(crate) unsafe fn cannot_take(
    ctx: *mut KotlinContext,
    function: *const c_char,
    arguments: Option<c_int>,
) -> bool {
    // SAFETY: The caller lends the context, whose registry owns every row.
    unsafe {
        let scope = cbm_kotlin_name_context(ctx);
        scope.has_row(function, |row| row.takes(None))
            && !scope.has_row(function, |row| row.takes(arguments))
    }
}

/// Whether a function with this name takes the arguments of the call for certain.
///
/// # Safety
///
/// The context is live, the function is a C string and the call belongs to its tree.
pub(crate) unsafe fn surely_takes(
    ctx: *mut KotlinContext,
    function: *const c_char,
    site: &RawNode,
) -> bool {
    // SAFETY: The caller lends the context, whose registry owns every row.
    unsafe {
        let types = KnownArguments::new(ctx, BorrowedNode::from_root(site));
        cbm_kotlin_name_context(ctx)
            .has_row(function, |row| types.surely_fit(row.function))
    }
}

/// Whether a library function with this name can take this many arguments.
/// The registry does not know the parameters of library functions, so the ones
/// with a fixed number are listed here.
fn library_takes(name: &CStr, arguments: Option<c_int>) -> bool {
    let (least, most) = match name.to_bytes() {
        b"emptyArray" | b"emptyList" | b"emptyMap" | b"emptySequence"
        | b"emptySet" | b"naturalOrder" | b"readLine" | b"readln"
        | b"readlnOrNull" | b"reverseOrder" => (0, 0),
        b"TODO" | b"println" => (0, 1),
        b"arrayOfNulls" | b"error" | b"lazyOf" | b"print" | b"run"
        | b"runCatching" | b"sequence" => (1, 1),
        b"assert" | b"buildString" | b"check" | b"checkNotNull"
        | b"generateSequence" | b"lazy" | b"require" | b"requireNotNull" => {
            (1, 2)
        }
        b"compareValues" | b"repeat" | b"synchronized" | b"with" => (2, 2),
        b"maxOf" | b"minOf" => (2, c_int::MAX),
        _ => (0, c_int::MAX),
    };
    arguments.is_none_or(|count| (least..=most).contains(&count))
}

/// How sure it is that a bare name means this function. If the library has a
/// function that takes as many arguments, only their types can decide, and
/// nothing compares those. An import of the name does not settle it: if no
/// imported function fits, Kotlin takes the library's. The pass over one file
/// is sure, since it knows only functions that the file itself declares.
///
/// # Safety
///
/// The context is live and the function is a C string.
pub(crate) unsafe fn function_confidence(
    ctx: *mut KotlinContext,
    name: &CStr,
    arguments: Option<c_int>,
    function: *const c_char,
) -> f32 {
    // SAFETY: The caller lends the context, whose registry owns every row.
    unsafe {
        let scope = cbm_kotlin_name_context(ctx);
        let library = scope.library_name(name, Kind::Function);
        if scope.cross_type_short.is_null()
            || library.is_null()
            || CStr::from_ptr(library) == CStr::from_ptr(function)
            || !library_takes(name, arguments)
        {
            0.95
        } else {
            0.75
        }
    }
}

/// The member or extension that a call on `owner` with this many arguments
/// means. Null if the class has no method of this name, or none fits. If none
/// fits, the call at `site` records the found one as rejected, so that the lookup
/// by name does not bring it back.
///
/// # Safety
///
/// The caller lends a live context and C strings.
pub(crate) unsafe fn member_for(
    ctx: *mut KotlinContext,
    owner: *const c_char,
    name: *const c_char,
    arguments: Option<c_int>,
    site: &RawNode,
) -> *const RegisteredFunc {
    // SAFETY: The caller lends the context, whose registry owns every row.
    unsafe {
        let found = kotlin_lookup_method(ctx, owner, name);
        let (false, Some(arguments)) = (found.is_null(), arguments) else {
            return found;
        };
        let registry = cbm_kotlin_name_context(ctx).registry;
        let (owner, name) = (CStr::from_ptr(owner), CStr::from_ptr(name));
        let fits = overload_for(registry, owner, name, found, arguments);
        if !fits.is_null() {
            return fits;
        }
        let own = own_extension(ctx, owner, name, arguments);
        if own.is_null() {
            reject(ctx, site, found);
        }
        own
    }
}

/// Whether a call without a receiver can as well mean a function of the package that is
/// no extension. The number of arguments cannot tell the two apart, so the extension
/// needs argument types that fit it better.
///
/// # Safety
///
/// The context and the call are live, and the registry owns the extension.
pub(crate) unsafe fn is_plain_function_as_likely(
    ctx: *mut KotlinContext,
    extension: *const RegisteredFunc,
    site: &RawNode,
) -> bool {
    // SAFETY: The caller lends the context, whose registry owns every row.
    unsafe {
        let function = cbm_kotlin_function_name(extension);
        let call = BorrowedNode::from_root(site);
        let scope = cbm_kotlin_name_context(ctx);
        let (false, true, Some(arguments)) = (
            function.extension_of.is_null(),
            scope.has_package(),
            argument_count(call),
        ) else {
            return false;
        };
        let name = CStr::from_ptr(function.short);
        let plain = scope.named(name, scope.join(scope.package, name), |row| {
            row.extension_of.is_null() && row.takes(Some(arguments))
        });
        plain.is_some_and(|plain| {
            let types = KnownArguments::new(ctx, call);
            types.exact(extension) <= types.exact(plain.function)
        })
    }
}

struct Overloads {
    arguments: c_int,
    rows: Vec<*const RegisteredFunc>,
}

impl Overloads {
    /// Add the methods `class.name` that take the arguments.
    ///
    /// # Safety
    ///
    /// The registry is live, and the names are C strings.
    unsafe fn visit(
        &mut self,
        registry: *const TypeRegistry,
        class: *const c_char,
        name: *const c_char,
    ) {
        let mut layer = registry;
        // SAFETY: The caller lends the registry and the names.
        unsafe {
            while !layer.is_null() {
                cbm_registry_visit_overloads(
                    layer,
                    class,
                    name,
                    collect_overload,
                    ptr::from_mut(self).cast(),
                );
                layer = cbm_registry_fallback(layer);
            }
        }
    }
}

unsafe extern "C" fn collect_overload(
    ctx: *mut c_void,
    _index: c_int,
    row: *const RegisteredFunc,
    _signature: Type,
    _min_params: c_int,
) -> bool {
    // SAFETY: The synchronous visitor lends the list and a live row.
    unsafe {
        let overloads = &mut *ctx.cast::<Overloads>();
        if cbm_kotlin_function_takes(row, overloads.arguments) {
            overloads.rows.push(row);
        }
    }
    false
}

/// The type of a call of `method`, or null if it is not known. Overloads that take as
/// many arguments can return other types. Then the types of the arguments decide.
///
/// # Safety
///
/// The context and the call are live, and the registry owns the method.
pub(crate) unsafe fn call_return(
    ctx: *mut KotlinContext,
    method: *const RegisteredFunc,
    site: &RawNode,
) -> Type {
    // SAFETY: The caller lends the context, whose registry owns every row.
    unsafe {
        let declared = cbm_kotlin_bare_signature_return(method);
        let function = cbm_kotlin_function_name(method);
        let call = BorrowedNode::from_root(site);
        let (false, Some(arguments)) =
            (function.receiver.is_null(), argument_count(call))
        else {
            return declared;
        };
        let mut overloads = Overloads {
            arguments,
            rows: Vec::new(),
        };
        let registry = cbm_kotlin_name_context(ctx).registry;
        overloads.visit(registry, function.receiver, function.short);
        // The same class can have a full and a short name here.
        let class = |row: *const RegisteredFunc| {
            let returns = cbm_kotlin_bare_signature_return(row);
            let name = if returns.is_null() {
                ptr::null()
            } else {
                kt_type_qn_of(returns)
            };
            (!name.is_null()).then(|| {
                let name = CStr::from_ptr(name).to_bytes();
                name.rsplit(|&byte| byte == b'.').next().unwrap_or(name)
            })
        };
        // A function with an expression body can have no written type.
        let agree = |rows: &[*const RegisteredFunc]| {
            let mut known = rows.iter().filter_map(|&row| class(row));
            let first = known.next();
            known.all(|other| Some(other) == first)
        };
        if agree(&overloads.rows) {
            return declared;
        }
        let types = KnownArguments::new(ctx, call);
        overloads.rows.retain(|&row| types.fit(row));
        if !agree(&overloads.rows) {
            // Kotlin prefers the overload that declares the very type of an argument.
            let best = overloads.rows.iter().map(|&row| types.exact(row)).max();
            overloads.rows.retain(|&row| Some(types.exact(row)) == best);
        }
        match overloads.rows[..] {
            [first, ..] if agree(&overloads.rows) => {
                cbm_kotlin_bare_signature_return(first)
            }
            _ => ptr::null(),
        }
    }
}

/// Like [`member_for`], but not a member that the type of an argument rules out. An extension
/// that takes the arguments comes then, and null if there is none.
///
/// # Safety
///
/// The caller lends a live context, C strings and a call from its tree.
pub(crate) unsafe fn callee(
    ctx: *mut KotlinContext,
    owner: *const c_char,
    name: *const c_char,
    arguments: Option<c_int>,
    site: &RawNode,
) -> *const RegisteredFunc {
    // SAFETY: The caller lends the context, whose registry owns every row.
    unsafe {
        let found = member_for(ctx, owner, name, arguments, site);
        let (false, Some(count)) = (found.is_null(), arguments) else {
            return found;
        };
        let member = cbm_kotlin_function_name(found);
        if member.receiver.is_null() || !member.extension_of.is_null() {
            return found;
        }
        let types = KnownArguments::new(ctx, BorrowedNode::from_root(site));
        if !types.rule_out(member.receiver, name) {
            return found;
        }
        let extension = own_extension(
            ctx,
            CStr::from_ptr(owner),
            CStr::from_ptr(name),
            count,
        );
        if !extension.is_null() && types.fit(extension) {
            return extension;
        }
        reject(ctx, site, found);
        // A class can have another overload of a method than its parent.
        let mut overloads = Overloads {
            arguments: count,
            rows: Vec::new(),
        };
        let registry = cbm_kotlin_name_context(ctx).registry;
        for class in ancestors(registry, CStr::from_ptr(owner)) {
            overloads.visit(registry, class.as_ptr(), name);
        }
        overloads
            .rows
            .into_iter()
            .find(|&row| types.fit(row))
            .unwrap_or(ptr::null())
    }
}

/// Record that a call means this property, so that the lookup by name does not bring up a
/// method or an extension of any class. A function without a receiver stays possible, since
/// the type of the property may not take the arguments.
pub(crate) unsafe fn reject_methods(
    ctx: *mut KotlinContext,
    site: &RawNode,
    property: *const c_char,
) {
    // SAFETY: The caller lends the context and the name.
    unsafe {
        cbm_kotlin_emit_bare_call(
            ctx,
            site,
            property,
            c"lsp_kt_rejected_methods".as_ptr(),
            ptr::null(),
            0.0,
        );
    }
}

/// Record that a call does not mean this function, so that the lookup by name does not
/// bring it back.
pub(crate) unsafe fn reject(
    ctx: *mut KotlinContext,
    site: &RawNode,
    function: *const RegisteredFunc,
) {
    // SAFETY: The caller lends the context, whose registry owns the row.
    unsafe {
        cbm_kotlin_emit_bare_call(
            ctx,
            site,
            cbm_kotlin_function_name(function).qualified,
            c"lsp_kt_rejected".as_ptr(),
            ptr::null(),
            0.0,
        );
    }
}

/// The project's own extension that a call `receiver.name(..)` with this many
/// arguments means, when the library class `receiver` has a function with this
/// name too. Kotlin looks at explicit imports, the file's own package and star
/// imports before the library's extensions.
///
/// # Safety
///
/// The caller lends a live context and C strings.
pub(crate) unsafe fn own_extension(
    ctx: *mut KotlinContext,
    receiver: &CStr,
    name: &CStr,
    arguments: c_int,
) -> *const RegisteredFunc {
    // SAFETY: The caller lends the context, whose registry owns every row.
    unsafe {
        let scope = cbm_kotlin_name_context(ctx);
        // An extension of a parent is one of the class too. The class itself comes first.
        let classes = ancestors(scope.registry, receiver);
        let distance = |row: &FunctionName| {
            let class =
                receiver_leaf(CStr::from_ptr(row.extension_of).to_bytes());
            classes
                .iter()
                .position(|own| class == receiver_leaf(own.to_bytes()))
        };
        let fits = |row: &FunctionName| {
            !row.extension_of.is_null()
                && distance(row).is_some()
                && row.takes(Some(arguments))
        };
        let named = |qn| scope.named(name, qn, fits);
        if let Some(qn) = scope.imported_name(ctx, name, Kind::Function) {
            return named(qn).map_or(ptr::null(), |row| row.function);
        }
        let own = if scope.has_package() {
            named(scope.join(scope.package, name))
        } else {
            None
        };
        own.or_else(|| {
            scope.sole_function(name, |row, qn| {
                scope.shares_default_package(qn) && fits(row)
            })
        })
        .or_else(|| {
            scope
                .wildcards()
                .filter_map(|package| named(scope.join(package, name)))
                .min_by_key(|row| distance(row))
        })
        .map_or(ptr::null(), |row| row.function)
    }
}

/// The functions with the name and the receiver of `found` that take this many arguments.
pub(crate) unsafe fn overloads(
    ctx: *const KotlinContext,
    found: *const RegisteredFunc,
    arguments: Option<c_int>,
) -> Vec<*const RegisteredFunc> {
    // SAFETY: The caller lends the context, whose registry owns every row and its strings.
    unsafe {
        let text = |text: *const c_char| {
            (!text.is_null()).then(|| CStr::from_ptr(text))
        };
        let key = |row: &FunctionName| {
            (
                text(row.qualified),
                text(row.receiver),
                text(row.extension_of),
            )
        };
        let wanted = key(&cbm_kotlin_function_name(found));
        let mut registry = cbm_kotlin_name_context(ctx).registry;
        let mut rows = Vec::new();
        while !registry.is_null() {
            let functions = cbm_kotlin_registry_functions(registry);
            rows.extend(
                (0..functions.count)
                    .map(|index| cbm_kotlin_registry_function(registry, index))
                    .filter(|row| key(row) == wanted && row.takes(arguments))
                    .map(|row| row.function),
            );
            registry = functions.fallback;
        }
        rows
    }
}

/// `List` for `kotlin.collections.List<T>?`.
fn receiver_leaf(text: &[u8]) -> &[u8] {
    let end = text
        .iter()
        .position(|byte| matches!(byte, b'<' | b'?'))
        .unwrap_or(text.len());
    let text = text[..end].trim_ascii();
    let start = text.iter().rposition(|&byte| byte == b'.');
    &text[start.map_or(0, |dot| dot + 1)..]
}
