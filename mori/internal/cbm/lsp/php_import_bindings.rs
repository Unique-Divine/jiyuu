//! Bind PHP imports using the pipeline's evidence about their destination files.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::native_type_registry::Arena;
use crate::php_names::dotted;
use crate::php_resolver::native::PhpContext;

#[repr(C)]
struct Import {
    local: *const c_char,
    path: *const c_char,
    target: *const c_char,
    kind: c_int,
}

#[repr(C)]
struct Definition {
    qn: *const c_char,
    name: *const c_char,
    label: *const c_char,
    module: *const c_char,
}

unsafe extern "C" {
    fn cbm_php_pipeline_binding_count(bindings: *const c_void) -> c_int;
    fn cbm_php_pipeline_import_view(bindings: *const c_void, i: c_int)
    -> Import;
    fn cbm_php_pipeline_definition_view(
        defs: *const c_void,
        i: c_int,
    ) -> Definition;
    pub(crate) fn php_lsp_add_use(
        ctx: *mut PhpContext,
        local: *const c_char,
        target: *const c_char,
        kind: c_int,
    );
    fn cbm_php_reserve_external_uses(ctx: *mut PhpContext, count: c_int)
    -> bool;
    fn cbm_php_append_external_use(ctx: *mut PhpContext, qn: *const c_char);
}

pub(crate) const CLASS: c_int = 0;
const FUNCTION: c_int = 1;
const CONSTANT: c_int = 2;

/// # Safety
/// A non-null pointer borrows a live NUL-terminated string.
unsafe fn bytes<'a>(text: *const c_char) -> Option<&'a [u8]> {
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) }.to_bytes())
}

impl Import {
    fn use_kind(&self) -> c_int {
        match self.kind {
            FUNCTION => FUNCTION,
            CONSTANT => CONSTANT,
            _ => CLASS,
        }
    }

    /// # Safety
    /// The field strings, file arena, and definition rows are borrowed from C.
    /// The target is non-null for a bound import.
    unsafe fn resolved_name(
        &self,
        arena: *mut Arena,
        defs: *const c_void,
        count: c_int,
    ) -> *const c_char {
        let Some(path) = (unsafe { bytes(self.path) }) else {
            return self.target;
        };
        let leaf = path
            .rsplit(|&byte| byte == b'\\')
            .next()
            .unwrap_or_default();
        if leaf.is_empty() {
            return self.target;
        }
        let target = unsafe { CStr::from_ptr(self.target) }.to_bytes();
        let module = target.strip_suffix(b".__file__");
        let mut found = ptr::null();
        for i in 0..count {
            let def = unsafe { cbm_php_pipeline_definition_view(defs, i) };
            if unsafe { bytes(def.name) } != Some(leaf) {
                continue;
            }
            let (Some(qn), Some(label)) =
                (unsafe { bytes(def.qn) }, unsafe { bytes(def.label) })
            else {
                continue;
            };
            let in_file =
                module.is_some() && module == unsafe { bytes(def.module) };
            if !in_file && qn != target {
                continue;
            }
            let kind_matches = match self.kind {
                FUNCTION => label == b"Function",
                CONSTANT => matches!(label, b"Constant" | b"Variable"),
                _ => {
                    matches!(label, b"Class" | b"Interface" | b"Trait" | b"Enum")
                }
            };
            if !kind_matches {
                continue;
            }
            if let Some(previous) = unsafe { bytes(found) }
                && previous != qn
            {
                found = ptr::null();
                break;
            }
            found = def.qn;
        }
        if !found.is_null() {
            return found;
        }
        unsafe { dotted(arena, path.strip_prefix(b"\\").unwrap_or(path)) }
    }
}

/// # Safety
/// C supplies a live file context and its arena, nullable import evidence,
/// and the definition rows used to resolve its bound imports.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_bind_pipeline_imports(
    ctx: *mut PhpContext,
    arena: *mut Arena,
    bindings: *const c_void,
    defs: *const c_void,
    def_count: c_int,
) -> bool {
    let count = unsafe { cbm_php_pipeline_binding_count(bindings) };
    if count < 0 {
        return false;
    }
    for i in 0..count {
        let import = unsafe { cbm_php_pipeline_import_view(bindings, i) };
        if !import.local.is_null() && !import.target.is_null() {
            let target = unsafe { import.resolved_name(arena, defs, def_count) };
            unsafe {
                php_lsp_add_use(ctx, import.local, target, import.use_kind())
            };
        }
    }
    true
}

/// # Safety
/// C supplies a live file context and its arena, and nullable import evidence.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_collect_external_uses(
    ctx: *mut PhpContext,
    arena: *mut Arena,
    bindings: *const c_void,
) {
    let count = unsafe { cbm_php_pipeline_binding_count(bindings) };
    if count < 0 || !unsafe { cbm_php_reserve_external_uses(ctx, count) } {
        return;
    }
    for i in 0..count {
        let import = unsafe { cbm_php_pipeline_import_view(bindings, i) };
        if import.kind != CLASS
            || !import.target.is_null()
            || import.local.is_null()
            || unsafe { *import.local } == 0
        {
            continue;
        }
        if let Some(path) = unsafe { bytes(import.path) }
            && !path.is_empty()
        {
            let qn = unsafe {
                dotted(arena, path.strip_prefix(b"\\").unwrap_or(path))
            };
            if !qn.is_null() {
                unsafe { cbm_php_append_external_use(ctx, qn) };
            }
        }
    }
}
