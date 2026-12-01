//! Register a Java file's extracted types and methods in its local registry.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;

use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::java_type_name::cbm_arena_strdup;
use crate::java_type_node::{
    cbm_arena_sprintf, cbm_arena_strndup, cbm_ffi_mark_written,
};
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_arena_alloc, cbm_registry_lookup_type,
};

type Names = *const *const c_char;
type Types = *const Type;

#[repr(C)]
struct Definition {
    qualified: *const c_char,
    name: *const c_char,
    label: *const c_char,
    parent: *const c_char,
    bases: Names,
    ordered_params: Names,
    ordered_count: c_int,
    legacy_params: Names,
    param_names: Names,
    return_type: *const c_char,
    legacy_returns: Names,
}

#[repr(C)]
struct OwnType {
    bases: *mut Names,
    interface: bool,
}

unsafe extern "C" {
    fn cbm_java_file_def(defs: *const c_void, index: c_int) -> Definition;
    pub(crate) fn cbm_java_add_file_type(
        registry: *mut TypeRegistry,
        qualified: *const c_char,
        name: *const c_char,
        namespace: *const c_char,
        interface: bool,
        embedded: Names,
    );
    fn cbm_java_file_own_type(
        registry: *mut TypeRegistry,
        qualified: *const c_char,
    ) -> OwnType;
    pub(crate) fn cbm_java_add_file_func(
        registry: *mut TypeRegistry,
        arena: *mut Arena,
        qualified: *const c_char,
        name: *const c_char,
        receiver: *const c_char,
        param_names: Names,
        params: Types,
        returns: Types,
    );
    fn cbm_registry_index_types_into(
        registry: *mut TypeRegistry,
        index_arena: *mut Arena,
    );
    pub(crate) fn java_parse_signature_text(
        arena: *mut Arena,
        text: *const c_char,
        parent: *const c_char,
        module: *const c_char,
        registry: *const TypeRegistry,
    ) -> Type;
}

impl Definition {
    // The rows iterator checks all required pointers before yielding a row.
    fn label(&self) -> &[u8] {
        // SAFETY: C lends the label string through registration.
        unsafe { CStr::from_ptr(self.label).to_bytes() }
    }

    fn is_type(&self) -> bool {
        matches!(self.label(), b"Class" | b"Interface" | b"Enum" | b"Type")
    }

    fn is_method(&self) -> bool {
        matches!(self.label(), b"Method" | b"Function" | b"Constructor")
    }
}

struct Registrar {
    arena: *mut Arena,
    registry: *mut TypeRegistry,
    module: *const c_char,
    java_lang: Names,
}

/// # Safety
///
/// A non-null pointer must address a live C string.
pub(crate) unsafe fn nonempty(text: *const c_char) -> bool {
    // SAFETY: A non-null text pointer is a borrowed C string.
    !text.is_null() && unsafe { *text != 0 }
}

unsafe fn terminated<T>(
    mut list: *const *const T,
) -> impl Iterator<Item = *const T> {
    std::iter::from_fn(move || {
        if list.is_null() {
            return None;
        }
        // SAFETY: The input is a null-terminated native list.
        unsafe {
            let item = *list;
            if item.is_null() {
                return None;
            }
            list = list.add(1);
            Some(item)
        }
    })
}

/// # Safety
///
/// The arena stays live and the iterator yields exactly `count` entries.
pub(crate) unsafe fn arena_list<T>(
    arena: *mut Arena,
    count: usize,
    items: impl Iterator<Item = *const T>,
) -> *const *const T {
    let bytes = (count + 1) * size_of::<*const T>();
    // SAFETY: The arena stays live through registration and owns the list.
    unsafe {
        let list = cbm_arena_alloc(arena, bytes).cast::<*const T>();
        if list.is_null() {
            return null();
        }
        for (i, item) in items.chain(std::iter::once(null())).enumerate() {
            list.add(i).write(item);
        }
        cbm_ffi_mark_written(list.cast(), bytes);
        list
    }
}

/// # Safety
///
/// The arena and optional registry stay live. A non-null `texts` lends
/// `count` entries when the count is positive. All non-null strings are
/// NUL-terminated and stay live through parsing.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_java_file_signature_params(
    arena: *mut Arena,
    texts: Names,
    count: c_int,
    parent: *const c_char,
    module: *const c_char,
    registry: *const TypeRegistry,
) -> Types {
    if count <= 0 {
        return null();
    }
    // SAFETY: The native list has this many readable entries, or is absent.
    // The arena owns the resulting list, including its terminator.
    unsafe {
        arena_list(
            arena,
            count as usize,
            (0..count as usize).map(|i| {
                let text = if texts.is_null() {
                    null()
                } else {
                    *texts.add(i)
                };
                if !nonempty(text)
                    || (*text == b'?' as c_char && *text.add(1) == 0)
                {
                    return cbm_type_unknown();
                }
                let parsed = java_parse_signature_text(
                    arena, text, parent, module, registry,
                );
                if parsed.is_null() {
                    cbm_type_unknown()
                } else {
                    parsed
                }
            }),
        )
    }
}

impl Registrar {
    // Each input belongs to the file definitions or this registry's arena.
    unsafe fn parent_of(&self, name: *const c_char) -> *const c_char {
        // SAFETY: The pointer is a live C string.
        unsafe {
            CStr::from_ptr(name)
                .to_bytes()
                .iter()
                .rposition(|&byte| byte == b'.')
                .map_or(null(), |dot| {
                    cbm_arena_strndup(self.arena.cast(), name, dot)
                })
        }
    }

    unsafe fn base_name(
        &self,
        def: &Definition,
        base: *const c_char,
    ) -> *const c_char {
        // SAFETY: C lends the strings and name table through registration.
        unsafe {
            if !nonempty(base) {
                return c"java.lang.Object".as_ptr();
            }
            let spelling = CStr::from_ptr(base).to_bytes();
            let base = spelling
                .iter()
                .position(|&byte| byte == b'<')
                .map_or(base, |angle| {
                    cbm_arena_strndup(self.arena.cast(), base, angle)
                });
            if base.is_null() {
                return null();
            }
            let spelling = CStr::from_ptr(base).to_bytes();
            if !spelling.contains(&b'.') {
                if terminated(self.java_lang)
                    .any(|name| CStr::from_ptr(name).to_bytes() == spelling)
                {
                    let qualified = cbm_arena_sprintf(
                        self.arena.cast(),
                        c"java.lang.%s".as_ptr(),
                        base,
                    );
                    if !qualified.is_null() {
                        return qualified;
                    }
                }

                // Class definitions usually omit parent_class.
                let mut parent = if def.parent.is_null() {
                    self.parent_of(def.qualified)
                } else {
                    def.parent
                };
                while !parent.is_null() {
                    let candidate = cbm_arena_sprintf(
                        self.arena.cast(),
                        c"%s.%s".as_ptr(),
                        parent,
                        base,
                    );
                    if !cbm_registry_lookup_type(self.registry, candidate)
                        .is_null()
                    {
                        return candidate;
                    }
                    parent = self.parent_of(parent);
                }
                if nonempty(self.module) {
                    let candidate = cbm_arena_sprintf(
                        self.arena.cast(),
                        c"%s.%s".as_ptr(),
                        self.module,
                        base,
                    );
                    if !candidate.is_null() {
                        return candidate;
                    }
                }
            }
            cbm_arena_strdup(self.arena, base)
        }
    }

    unsafe fn fill_bases(&self, def: &Definition) {
        // SAFETY: The slot is in this registry and stays at the same address
        // while the arena allocates the base names and list.
        unsafe {
            if cbm_registry_lookup_type(self.registry, def.qualified).is_null() {
                return;
            }
            let slot = cbm_java_file_own_type(self.registry, def.qualified);
            if slot.bases.is_null() {
                return;
            }
            let count = terminated(def.bases).count();
            if count > 0 {
                *slot.bases = arena_list(
                    self.arena,
                    count,
                    terminated(def.bases).map(|base| self.base_name(def, base)),
                );
            }
            if (*slot.bases).is_null() && !slot.interface {
                *slot.bases = arena_list(
                    self.arena,
                    1,
                    std::iter::once(c"java.lang.Object".as_ptr()),
                );
            }
        }
    }

    unsafe fn add_method(&self, def: &Definition) {
        // SAFETY: Native constructors and the registry borrow the file's
        // strings and arena until registration completes.
        unsafe {
            let parse = |text| {
                java_parse_signature_text(
                    self.arena,
                    text,
                    def.parent,
                    self.module,
                    self.registry,
                )
            };
            let (param_names, params) =
                if !def.ordered_params.is_null() || def.ordered_count > 0 {
                    (
                        null(),
                        cbm_java_file_signature_params(
                            self.arena,
                            def.ordered_params,
                            def.ordered_count,
                            def.parent,
                            self.module,
                            self.registry,
                        ),
                    )
                } else if def.ordered_count == 0 {
                    let count = terminated(def.legacy_params).count();
                    let params = if count == 0 {
                        null()
                    } else {
                        arena_list(
                            self.arena,
                            count,
                            terminated(def.legacy_params).map(parse),
                        )
                    };
                    (def.param_names, params)
                } else {
                    (null(), null())
                };

            let return_text = if nonempty(def.return_type) {
                def.return_type
            } else {
                terminated(def.legacy_returns).next().unwrap_or(null())
            };
            let returns = if return_text.is_null() {
                null()
            } else {
                arena_list(self.arena, 1, std::iter::once(parse(return_text)))
            };
            cbm_java_add_file_func(
                self.registry,
                self.arena,
                def.qualified,
                def.name,
                def.parent,
                param_names,
                params,
                returns,
            );
        }
    }
}

/// # Safety
///
/// C lends the file definitions, registry, arenas, and names for registration.
/// Definition strings outlive the registry rows that borrow them.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_register_file_defs(
    arena: *mut Arena,
    registry: *mut TypeRegistry,
    index_arena: *mut Arena,
    defs: *const c_void,
    count: c_int,
    package: *const c_char,
    module: *const c_char,
    java_lang: Names,
) {
    let registrar = Registrar {
        arena,
        registry,
        module,
        java_lang,
    };
    // SAFETY: Every projected row is within the array C lends, and registry
    // operations use the live file registry and arena.
    unsafe {
        let rows = || {
            (0..count)
                .map(|i| cbm_java_file_def(defs, i))
                .filter(|def| {
                    !def.qualified.is_null()
                        && !def.name.is_null()
                        && !def.label.is_null()
                })
        };
        let namespace = if nonempty(package) {
            package
        } else if nonempty(module) {
            module
        } else {
            null()
        };
        // Add all local type stubs before qualifying any base class.
        for def in rows().filter(Definition::is_type) {
            if cbm_registry_lookup_type(registry, def.qualified).is_null() {
                cbm_java_add_file_type(
                    registry,
                    def.qualified,
                    def.name,
                    if namespace.is_null() {
                        def.qualified
                    } else {
                        namespace
                    },
                    def.label() == b"Interface",
                    null(),
                );
            }
        }
        if !index_arena.is_null() {
            cbm_registry_index_types_into(registry, index_arena);
        }
        for def in rows().filter(Definition::is_type) {
            registrar.fill_bases(&def);
        }
        for def in rows().filter(Definition::is_method) {
            registrar.add_method(&def);
        }
    }
}
