//! Resolve Rust files as a batch and copy their result rows into the caller's arena.

use std::ffi::{c_char, c_int, c_void};
use std::ptr::{null, null_mut};

use crate::ffi_output;
use crate::native_parser::RawTree;
use crate::native_type_registry::{Arena, cbm_arena_alloc, cbm_arena_strdup};
use crate::php_run::{cbm_arena_destroy, cbm_arena_init};

type Name = *const c_char;

#[repr(C)]
struct BatchFile {
    source: Name,
    length: c_int,
    module: Name,
    tree: *mut RawTree,
    definitions: *mut c_void,
    definition_count: c_int,
    import_names: *const Name,
    import_paths: *const Name,
    import_count: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Call {
    caller: Name,
    callee: Name,
    strategy: Name,
    confidence: f32,
    reason: Name,
    kind: c_int,
    start: u32,
    end: u32,
    source_origin: c_int,
    callee_signature: Name,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Calls {
    items: *mut Call,
    count: c_int,
    capacity: c_int,
}

unsafe extern "C" {
    fn cbm_run_rust_lsp_cross(
        arena: *mut Arena,
        source: Name,
        length: c_int,
        module: Name,
        definitions: *mut c_void,
        definition_count: c_int,
        import_names: *const Name,
        import_paths: *const Name,
        import_count: c_int,
        tree: *mut RawTree,
        out: &mut Calls,
    );
}

impl Calls {
    const EMPTY: Self = Self {
        items: null_mut(),
        count: 0,
        capacity: 0,
    };

    /// # Safety
    /// The rows and both arenas must remain live through the copy.
    unsafe fn copy_to(&self, arena: *mut Arena) -> Self {
        if self.count <= 0 {
            return Self::EMPTY;
        }
        let count = self.count as usize;
        let Some(bytes) = count.checked_mul(size_of::<Call>()) else {
            return Self::EMPTY;
        };
        // SAFETY: The old rows remain valid until the scratch arena is destroyed.
        unsafe {
            let items = cbm_arena_alloc(arena, bytes).cast::<Call>();
            if items.is_null() {
                return Self::EMPTY;
            }
            for index in 0..count {
                let src = *self.items.add(index);
                ffi_output::write(
                    items.add(index),
                    Call {
                        caller: cbm_arena_strdup(arena, src.caller),
                        callee: cbm_arena_strdup(arena, src.callee),
                        strategy: cbm_arena_strdup(arena, src.strategy),
                        reason: cbm_arena_strdup(arena, src.reason),
                        source_origin: 0,
                        callee_signature: null(),
                        ..src
                    },
                );
            }
            Self {
                items,
                count: self.count,
                capacity: 0,
            }
        }
    }
}

/// # Safety
/// C owns the output and scratch arenas and both file_count-element arrays.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_run_batch(
    arena: *mut Arena,
    scratch: *mut Arena,
    files: *const BatchFile,
    file_count: c_int,
    output: *mut Calls,
) {
    if files.is_null() || file_count <= 0 || output.is_null() {
        return;
    }
    // SAFETY: Each file lends its live strings, definitions and optional cached tree.
    unsafe {
        for index in 0..file_count as usize {
            let file = &*files.add(index);
            let out = output.add(index);
            ffi_output::write(out, Calls::EMPTY);
            if file.source.is_null() || file.length <= 0 {
                continue;
            }
            cbm_arena_init(scratch);
            let mut calls = Calls::EMPTY;
            ffi_output::written(&calls, 1);
            cbm_run_rust_lsp_cross(
                scratch,
                file.source,
                file.length,
                file.module,
                file.definitions,
                file.definition_count,
                file.import_names,
                file.import_paths,
                file.import_count,
                file.tree,
                &mut calls,
            );
            ffi_output::write(out, calls.copy_to(arena));
            cbm_arena_destroy(scratch);
        }
    }
}
