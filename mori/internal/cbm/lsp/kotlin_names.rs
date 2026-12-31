//! Resolve Kotlin class and function names against imports and registry rows.

use std::ffi::{CStr, c_char, c_int};
use std::ptr;

use crate::native_hash_table::{HashTable, cbm_ht_get};
use crate::native_type_registry::{
    Arena, RegisteredFunc, TypeRegistry, cbm_arena_strdup, cbm_arena_strndup,
    cbm_registry_lookup_func, cbm_registry_lookup_type,
};

const UNKNOWN: c_int = 0;
const TYPE: c_int = 1;
const FUNCTION: c_int = 2;
const WILDCARD: c_int = 4;

#[repr(C)]
struct KotlinContext {
    _opaque: [u8; 0],
}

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
}

#[repr(C)]
struct FunctionName {
    qualified: *const c_char,
    short: *const c_char,
    receiver: *const c_char,
    extension: bool,
}

#[repr(C)]
struct RegistryFunctions {
    count: c_int,
    fallback: *const TypeRegistry,
}

unsafe extern "C" {
    fn cbm_kotlin_name_context(ctx: *const KotlinContext) -> NameContext;
    fn cbm_kotlin_registry_functions(
        registry: *const TypeRegistry,
    ) -> RegistryFunctions;
    fn cbm_kotlin_registry_function(
        registry: *const TypeRegistry,
        row: c_int,
    ) -> FunctionName;
    fn cbm_kotlin_function_name(row: *const RegisteredFunc) -> FunctionName;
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
                }
                Kind::Function => {
                    !cbm_registry_lookup_func(self.registry, qn).is_null()
                }
            }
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
                        }
                        _ => {}
                    }
                }
                row = kt_import_next(ctx, name.as_ptr(), row);
            }
        }
        None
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

    unsafe fn wildcard_or_default(
        &self,
        name: &CStr,
        kind: Kind,
    ) -> *const c_char {
        // SAFETY: The caller lends live import rows. The curated default
        // import list is static and the native accessor supplies its length.
        unsafe {
            for index in 0..self.count.max(0) as usize {
                let target = *self.targets.add(index);
                if *self.kinds.add(index) == WILDCARD && !target.is_null() {
                    let candidate = self.join(target, name);
                    if self.is_registered(candidate, kind) {
                        return candidate;
                    }
                }
            }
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

    /// The only top-level function with this name that `accept` takes.
    unsafe fn sole_function(
        &self,
        name: &CStr,
        accept: impl Fn(&FunctionName, &CStr) -> bool,
    ) -> *const c_char {
        let mut registry = self.registry;
        let mut only: Option<&CStr> = None;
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
                    if let Some(previous) = only {
                        if previous != qn {
                            return ptr::null();
                        }
                    } else {
                        only = Some(qn);
                    }
                }
                registry = rows.fallback;
            }
            only.map_or(ptr::null(), |qn| {
                cbm_arena_strdup(self.arena, qn.as_ptr())
            })
        }
    }

    /// Whether this file and a top-level declaration are both in the default
    /// package. A file without a `package` line has its module as the package,
    /// or none. Such declarations keep their graph name, which starts with the
    /// project, or have a package that was guessed from their folder.
    unsafe fn shares_default_package(&self, qn: &CStr, name: &CStr) -> bool {
        // SAFETY: The context lends NUL-terminated names or null.
        let [package, module, project] =
            [self.package, self.module, self.project].map(|text| {
                if text.is_null() {
                    b"".as_slice()
                } else {
                    unsafe { CStr::from_ptr(text) }.to_bytes()
                }
            });
        if !package.is_empty() && package != module {
            return false;
        }
        let Some(owner) = parent(qn.to_bytes(), name.to_bytes()) else {
            return false;
        };
        let folder = module
            .iter()
            .rposition(|&byte| byte == b'.')
            .map_or(b"".as_slice(), |dot| &module[..dot]);
        let within = |text: &[u8], prefix: &[u8]| {
            !prefix.is_empty()
                && text
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with(b"."))
        };
        within(owner, project)
            || folder
                .strip_suffix(owner)
                .is_some_and(|rest| rest.ends_with(b"."))
    }

    /// Like `shares_default_package`, but not for a class inside another one.
    unsafe fn is_default_class(&self, qn: &CStr, name: &CStr) -> bool {
        // SAFETY: The registry is live and the owner name stays in the arena.
        unsafe {
            self.shares_default_package(qn, name)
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

/// `shop.Cart` without its last name `Cart`.
fn parent<'a>(qn: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    qn.strip_suffix(name)?.strip_suffix(b".")
}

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
            return cbm_arena_strdup(scope.arena, name.as_ptr());
        }
        if scope.has_package() {
            let candidate = scope.join(scope.package, name);
            if scope.is_registered(candidate, Kind::Class) {
                return candidate;
            }
        }
        if scope.is_registered(name.as_ptr(), Kind::Class) {
            return cbm_arena_strdup(scope.arena, name.as_ptr());
        }
        if let Some(imported) = scope.imported_name(ctx, name, Kind::Class) {
            return imported;
        }
        let short = if scope.cross_type_short.is_null() {
            ptr::null()
        } else {
            cbm_ht_get(scope.cross_type_short, name.as_ptr()).cast::<c_char>()
        };
        let short = (!short.is_null() && *short != 0).then_some(short);
        let imported = scope.wildcard_or_default(name, Kind::Class);
        if !imported.is_null() {
            // The file's own package comes before the library.
            return short
                .filter(|&qn| scope.is_default_class(CStr::from_ptr(qn), name))
                .unwrap_or(imported);
        }
        if let Some(qn) = short {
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
/// owns the result or lends it from a registry row.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_resolve_function_name(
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
            return cbm_arena_strdup(scope.arena, name.as_ptr());
        }
        if let Some(imported) = scope.imported_name(ctx, name, Kind::Function) {
            return imported;
        }
        if scope.has_package() {
            let candidate = scope.join(scope.package, name);
            if scope.is_registered(candidate, Kind::Function) {
                return candidate;
            }
        }
        if scope.is_registered(name.as_ptr(), Kind::Function) {
            return cbm_arena_strdup(scope.arena, name.as_ptr());
        }
        let imported = scope.wildcard_or_default(name, Kind::Function);
        if !imported.is_null() {
            // The file's own package comes before the library.
            let own = scope.sole_function(name, |row, qn| {
                !row.extension && scope.shares_default_package(qn, name)
            });
            return if own.is_null() { imported } else { own };
        }
        scope.sole_function(name, |_, _| true)
    }
}
