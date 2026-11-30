//! Resolved call rows shared by native batch resolvers.

use std::ffi::{c_char, c_int};
use std::ptr::{null, null_mut};

use crate::ffi_output;
use crate::native_type_registry::{Arena, cbm_arena_alloc, cbm_arena_strdup};

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Call {
    pub(crate) caller: *const c_char,
    pub(crate) callee: *const c_char,
    pub(crate) strategy: *const c_char,
    pub(crate) confidence: f32,
    pub(crate) reason: *const c_char,
    pub(crate) kind: c_int,
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(crate) source_origin: c_int,
    pub(crate) callee_sig: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Calls {
    items: *mut Call,
    pub(crate) count: c_int,
    capacity: c_int,
}

impl Calls {
    pub(crate) const EMPTY: Self = Self {
        items: null_mut(),
        count: 0,
        capacity: 0,
    };

    /// # Safety
    /// The buffer must contain initialized rows. First is nonnegative.
    pub(crate) unsafe fn span_from(
        &mut self,
        first: c_int,
        start: u32,
        end: u32,
    ) {
        for i in first..self.count {
            // SAFETY: The native resolver appended these rows to the file arena.
            unsafe {
                let row = &mut *self.items.add(i as usize);
                row.start = start;
                row.end = end;
                ffi_output::written(&raw const row.start, 2);
            }
        }
    }

    /// # Safety
    /// The rows and both arenas must remain live through the copy.
    pub(crate) unsafe fn copy_to(&self, arena: *mut Arena) -> Self {
        if self.count <= 0 {
            return Self::EMPTY;
        }
        let count = self.count as usize;
        let Some(bytes) = count.checked_mul(size_of::<Call>()) else {
            return Self::EMPTY;
        };
        // SAFETY: The scratch arena keeps the old rows valid throughout the copy.
        unsafe {
            let items = cbm_arena_alloc(arena, bytes).cast::<Call>();
            if items.is_null() {
                return Self::EMPTY;
            }
            for index in 0..count {
                let row = *self.items.add(index);
                ffi_output::write(
                    items.add(index),
                    Call {
                        caller: cbm_arena_strdup(arena, row.caller),
                        callee: cbm_arena_strdup(arena, row.callee),
                        strategy: cbm_arena_strdup(arena, row.strategy),
                        reason: cbm_arena_strdup(arena, row.reason),
                        source_origin: 0,
                        callee_sig: null(),
                        ..row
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
