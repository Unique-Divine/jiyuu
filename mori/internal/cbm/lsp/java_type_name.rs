//! Resolve Java type names in the order used by the native resolver.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;

use crate::java_type_node::JavaContext;
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_registry_lookup_type,
};

const NAME_CAPACITY: usize = 1024;
const IMPORT_TYPE: c_int = 0;
const IMPORT_ON_DEMAND: c_int = 2;

#[repr(C)]
struct TypeNameView {
    arena: *mut Arena,
    registry: *const TypeRegistry,
    module: *const c_char,
    package: *const c_char,
    enclosing: *const *const c_char,
    enclosing_depth: c_int,
    import_names: *const *const c_char,
    import_targets: *const *const c_char,
    import_kinds: *const c_int,
    import_count: c_int,
    java_lang_types: *const *const c_char,
}

type ShortTypeVisitor = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *const c_char,
    bool,
) -> bool;

unsafe extern "C" {
    pub(crate) fn cbm_java_type_import_row(
        ctx: *mut JavaContext,
        name: *const c_char,
        prev: c_int,
    ) -> c_int;
    fn cbm_java_visit_short_types(
        registry: *const TypeRegistry,
        name: *const c_char,
        visitor: ShortTypeVisitor,
        data: *mut c_void,
    );
    pub(crate) fn cbm_arena_strdup(
        arena: *mut Arena,
        name: *const c_char,
    ) -> *mut c_char;
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
}

struct ShortNameMatch<'a> {
    name: &'a CStr,
    qn: *const c_char,
}

unsafe extern "C" fn visit_short_type(
    data: *mut c_void,
    qn: *const c_char,
    short: *const c_char,
    is_alias: bool,
) -> bool {
    // SAFETY: The call borrows `ShortNameMatch` and the current registry row.
    unsafe {
        let found = &mut *data.cast::<ShortNameMatch<'_>>();
        if qn.is_null()
            || short.is_null()
            || is_alias
            || CStr::from_ptr(short) != found.name
        {
            return true;
        }
        if !found.qn.is_null() {
            found.qn = null();
            return false;
        }
        found.qn = qn;
        true
    }
}

impl TypeNameView {
    fn qualified(
        &self,
        prefix: &CStr,
        name: &CStr,
        require_registered: bool,
    ) -> Option<*const c_char> {
        let prefix = prefix.to_bytes();
        let name = name.to_bytes();
        let end = prefix.len() + 1 + name.len();
        if end >= NAME_CAPACITY {
            return None;
        }
        let mut qualified = [0; NAME_CAPACITY];
        qualified[..prefix.len()].copy_from_slice(prefix);
        qualified[prefix.len()] = b'.';
        qualified[prefix.len() + 1..end].copy_from_slice(name);
        let result = qualified.as_ptr().cast();
        // SAFETY: The buffer holds a terminated name and both native calls
        // borrow it only until returning. The arena owns the result.
        unsafe {
            cbm_ffi_mark_written(qualified.as_ptr().cast(), end + 1);
            if require_registered
                && cbm_registry_lookup_type(self.registry, result).is_null()
            {
                return None;
            }
            Some(cbm_arena_strdup(self.arena, result))
        }
    }
}

/// # Safety
///
/// C lends a live Java context, name, and view into the context. The view's
/// arrays are valid for the given counts, and `java_lang_types` ends in NULL.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_resolve_type_name(
    ctx: *mut JavaContext,
    name: *const c_char,
    view: &TypeNameView,
) -> *const c_char {
    // SAFETY: The context, registry, and arena remain live for the lookup.
    unsafe {
        let name = CStr::from_ptr(name);
        for index in (0..view.enclosing_depth).rev() {
            let outer = *view.enclosing.add(index as usize);
            if !outer.is_null()
                && let Some(qn) =
                    view.qualified(CStr::from_ptr(outer), name, true)
            {
                return qn;
            }
        }
        if !view.module.is_null()
            && *view.module != 0
            && let Some(qn) =
                view.qualified(CStr::from_ptr(view.module), name, true)
        {
            return qn;
        }

        let mut row = cbm_java_type_import_row(ctx, name.as_ptr(), -1);
        while row >= 0 {
            let index = row as usize;
            if *view.import_kinds.add(index) == IMPORT_TYPE
                && CStr::from_ptr(*view.import_names.add(index)) == name
            {
                return *view.import_targets.add(index);
            }
            row = cbm_java_type_import_row(ctx, name.as_ptr(), row);
        }
        if !view.package.is_null()
            && *view.package != 0
            && let Some(qn) =
                view.qualified(CStr::from_ptr(view.package), name, true)
        {
            return qn;
        }

        let mut java_lang = view.java_lang_types;
        while !(*java_lang).is_null() {
            if CStr::from_ptr(*java_lang) == name
                && let Some(qn) = view.qualified(c"java.lang", name, false)
            {
                return qn;
            }
            java_lang = java_lang.add(1);
        }

        for row in 0..view.import_count {
            let index = row as usize;
            if *view.import_kinds.add(index) == IMPORT_ON_DEMAND {
                let target = *view.import_targets.add(index);
                if !target.is_null()
                    && let Some(qn) =
                        view.qualified(CStr::from_ptr(target), name, true)
                {
                    return qn;
                }
            }
        }
        if !cbm_registry_lookup_type(view.registry, name.as_ptr()).is_null() {
            return cbm_arena_strdup(view.arena, name.as_ptr());
        }

        let mut found = ShortNameMatch { name, qn: null() };
        cbm_java_visit_short_types(
            view.registry,
            name.as_ptr(),
            visit_short_type,
            (&raw mut found).cast(),
        );
        if found.qn.is_null() {
            return null();
        }
        cbm_arena_strdup(view.arena, found.qn)
    }
}
