//! Shared per-thread work budget for TypeScript expressions and type text.
//! The default scales with source length. A negative balance stays unarmed
//! until the next reset, after the exhaustion warning for the current pass.

use std::cell::Cell;
use std::ffi::{c_char, c_long, c_ulong};

use crate::go_eval::native::Type;
use crate::native_type_registry::Arena;
use crate::ts_type_text::ffi::parse_native_type_text;

#[derive(Clone, Copy)]
struct Budget {
    remaining: c_long,
    warned: bool,
}

thread_local! {
    static WORK: Cell<Budget> = const { Cell::new(Budget { remaining: -1, warned: false }) };
    static DEGRADED: Cell<c_ulong> = const { Cell::new(0) };
}

fn reset(remaining: c_long) {
    WORK.set(Budget {
        remaining,
        warned: false,
    });
}

pub(crate) fn degraded_evaluations() -> c_ulong {
    DEGRADED.get()
}

pub(crate) fn record_degraded_evaluation() {
    DEGRADED.set(DEGRADED.get().wrapping_add(1));
}

pub(crate) fn charge_expression(warn: unsafe extern "C" fn()) -> bool {
    let mut budget = WORK.get();
    if budget.remaining < 0 {
        return true;
    }
    budget.remaining -= 16;
    let exhausted = budget.remaining < 0;
    let notify = exhausted && !budget.warned;
    budget.warned |= notify;
    WORK.set(budget);
    if notify {
        // SAFETY: The native warning callback has no arguments.
        unsafe { warn() };
    }
    !exhausted
}

/// The override is null, or points to a live NUL-terminated string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_reset_type_budget(
    source_len: usize,
    override_value: *const c_char,
) {
    // SAFETY: The native runtime lends the override for this call. Use the
    // native conversion to keep its whitespace and numeric-prefix behavior.
    let remaining = unsafe {
        if override_value.is_null() || *override_value == 0 {
            (source_len as c_long)
                .wrapping_mul(64)
                .wrapping_add(1_000_000)
        } else {
            let value = libc::atol(override_value);
            if value > 0 { value } else { -1 }
        }
    };
    reset(remaining);
}

/// The native resolver lends the live arena and optional NUL-terminated strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_parse_budgeted_type_text(
    arena: *mut Arena,
    text: *const c_char,
    module: *const c_char,
    warn: unsafe extern "C" fn(*const c_char),
) -> Type {
    let mut budget = WORK.get();
    let armed = budget.remaining >= 0;
    // SAFETY: The native resolver lends the inputs and the budget is local
    // to this synchronous parse.
    let ty = unsafe {
        parse_native_type_text(arena.cast(), text, module, &mut budget.remaining)
    };
    let notify = armed && budget.remaining < 0 && !budget.warned;
    budget.warned |= notify;
    WORK.set(budget);
    if notify {
        // SAFETY: The module remains live through the native warning.
        unsafe { warn(module) };
    }
    ty
}

#[cfg(feature = "native-engine-test-seams")]
#[unsafe(no_mangle)]
extern "C" fn cbm_ts_lsp_test_budget_remaining() -> c_long {
    WORK.get().remaining
}

#[cfg(feature = "native-engine-test-seams")]
#[unsafe(no_mangle)]
extern "C" fn cbm_ts_lsp_test_budget_warned() -> bool {
    WORK.get().warned
}

#[cfg(feature = "native-engine-test-seams")]
#[unsafe(no_mangle)]
extern "C" fn cbm_ts_lsp_test_set_type_budget(remaining: c_long) {
    reset(remaining);
}
