//! Process PHP cross-file batches and copy their results to the caller's arena.

use std::ffi::{c_char, c_int, c_void};
use std::ptr;

use crate::native_parser::RawTree;
use crate::native_type_registry::{Arena, cbm_arena_alloc};
use crate::php_run::{cbm_arena_destroy, cbm_arena_init};

#[repr(C)]
struct BatchFile {
    source: *const c_char,
    len: c_int,
    module: *const c_char,
    tree: *mut RawTree,
    defs: *mut c_void,
    def_count: c_int,
    import_names: *const *const c_char,
    import_qns: *const *const c_char,
    import_count: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Call {
    caller: *const c_char,
    callee: *const c_char,
    strategy: *const c_char,
    confidence: f32,
    reason: *const c_char,
    kind: c_int,
    start: u32,
    end: u32,
    source_origin: c_int,
    callee_sig: *const c_char,
}

#[repr(C)]
struct Calls {
    items: *mut Call,
    count: c_int,
    capacity: c_int,
}

unsafe extern "C" {
    fn cbm_arena_strdup(arena: *mut Arena, text: *const c_char) -> *mut c_char;
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn cbm_run_php_lsp_cross(
        arena: *mut Arena,
        source: *const c_char,
        len: c_int,
        module: *const c_char,
        defs: *mut c_void,
        def_count: c_int,
        import_names: *const *const c_char,
        import_qns: *const *const c_char,
        import_count: c_int,
        tree: *mut RawTree,
        out: &mut Calls,
    );
}

impl Calls {
    const EMPTY: Self = Self {
        items: ptr::null_mut(),
        count: 0,
        capacity: 0,
    };

    fn copy_to(&self, arena: *mut Arena) -> Self {
        if self.count <= 0 {
            return Self::EMPTY;
        }
        let count = self.count as usize;
        let bytes = count * size_of::<Call>();
        let items = unsafe { cbm_arena_alloc(arena, bytes) }.cast::<Call>();
        if items.is_null() {
            return Self::EMPTY;
        }
        let duplicate = |text: *const c_char| -> *const c_char {
            if text.is_null() {
                ptr::null()
            } else {
                unsafe { cbm_arena_strdup(arena, text) }
            }
        };
        for i in 0..count {
            let src = unsafe { *self.items.add(i) };
            let dst = Call {
                caller: duplicate(src.caller),
                callee: duplicate(src.callee),
                strategy: duplicate(src.strategy),
                reason: duplicate(src.reason),
                source_origin: 0,
                callee_sig: ptr::null(),
                ..src
            };
            unsafe { items.add(i).write(dst) };
        }
        unsafe { cbm_ffi_mark_written(items.cast(), bytes) };
        Self {
            items,
            count: self.count,
            capacity: 0,
        }
    }
}

/// # Safety
/// C lends the live output arena, writable scratch arena storage, and arrays
/// of file_count input and output entries. Each file's strings and cached
/// tree live until the batch returns.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_php_run_batch_rust(
    arena: *mut Arena,
    scratch: *mut Arena,
    files: *const BatchFile,
    file_count: c_int,
    out: *mut Calls,
) {
    if arena.is_null() || files.is_null() || file_count <= 0 || out.is_null() {
        return;
    }
    for i in 0..file_count as usize {
        let file = unsafe { &*files.add(i) };
        let dst = unsafe { out.add(i) };
        unsafe { dst.write(Calls::EMPTY) };
        if !file.source.is_null() && file.len > 0 {
            let mut temporary = Calls::EMPTY;
            unsafe {
                cbm_arena_init(scratch);
                cbm_ffi_mark_written(
                    ptr::from_ref(&temporary).cast(),
                    size_of::<Calls>(),
                );
                cbm_run_php_lsp_cross(
                    scratch,
                    file.source,
                    file.len,
                    file.module,
                    file.defs,
                    file.def_count,
                    file.import_names,
                    file.import_qns,
                    file.import_count,
                    file.tree,
                    &mut temporary,
                );
                dst.write(temporary.copy_to(arena));
                cbm_arena_destroy(scratch);
            }
        }
        unsafe { cbm_ffi_mark_written(dst.cast(), size_of::<Calls>()) };
    }
}
