//! Map Rust call sites and publish resolution rows and synthetic calls.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};

use crate::ffi_output;
use crate::native_type_registry::{Arena, cbm_arena_strdup};

type Name = *const c_char;

#[repr(C)]
struct Map {
    source: Name,
    original_source: Name,
    synthetic_start: u32,
    synthetic_end: u32,
    original_start: u32,
    active: bool,
}

#[repr(C)]
struct Output {
    arena: *mut Arena,
    caller: Name,
    site_start: u32,
    site_end: u32,
    synthetic_count: c_int,
    inject_synthetic: bool,
    has_resolved_calls: bool,
}

#[repr(C)]
struct Carrier {
    caller: Name,
    name: Name,
    site_start: u32,
    site_end: u32,
    must_resolve: *mut bool,
}

#[repr(C)]
struct Resolution {
    caller: Name,
    callee: Name,
    strategy: Name,
    reason: Name,
    confidence: f32,
    kind: c_uint,
    site_start: u32,
    site_end: u32,
}

unsafe extern "C" {
    fn cbm_rust_output_map(ctx: *const c_void) -> Map;
    fn cbm_rust_output_view(ctx: *mut c_void) -> Output;
    fn cbm_rust_output_carrier(ctx: *mut c_void, index: c_int) -> Carrier;
    fn cbm_rust_output_is_keyword(name: Name) -> bool;
    fn cbm_rust_output_push_carrier(
        ctx: *mut c_void,
        callee: Name,
        start: u32,
        end: u32,
        must_resolve: bool,
    );
    fn cbm_rust_output_push_resolution(ctx: *mut c_void, row: &Resolution);
}

fn leaf(name: &CStr) -> Name {
    let start = name
        .to_bytes()
        .iter()
        .rposition(|&byte| byte == b'.')
        .map_or(0, |dot| dot + 1);
    // SAFETY: The offset stays within the C string, including its terminator.
    unsafe { name.as_ptr().add(start) }
}

impl Output {
    fn has_site(&self) -> bool {
        self.site_end > self.site_start
    }

    /// # Safety
    /// The caller lends the output's live context, arena, and target string.
    unsafe fn inject_carrier(&self, ctx: *mut c_void, callee: &CStr) {
        if self.synthetic_count < 0 || self.caller.is_null() {
            return;
        }
        let short_name = leaf(callee);
        // SAFETY: The context keeps any appended rows and arena strings live.
        unsafe {
            if *short_name == 0 {
                return;
            }
            let name = cbm_arena_strdup(self.arena, short_name);
            let (start, end) = if self.has_site() {
                (self.site_start, self.site_end)
            } else {
                (0, 0)
            };
            cbm_rust_output_push_carrier(ctx, name, start, end, self.has_site());
        }
    }

    /// # Safety
    /// The caller lends the context and all names in the row.
    unsafe fn emit_resolved(
        &self,
        ctx: *mut c_void,
        callee: &CStr,
        strategy: Name,
        confidence: f32,
        reason: Name,
    ) {
        if !self.has_resolved_calls || self.caller.is_null() {
            return;
        }
        // SAFETY: The output context and strings are live through both writes.
        unsafe {
            self.push_resolution(
                ctx,
                Resolution {
                    caller: self.caller,
                    callee: callee.as_ptr(),
                    strategy,
                    reason,
                    confidence,
                    kind: 0,
                    site_start: self.site_start,
                    site_end: self.site_end,
                },
            );
            if self.inject_synthetic && self.has_site() {
                self.inject_carrier(ctx, callee);
            }
        }
    }

    /// # Safety
    /// The context and all non-null row strings stay live as long as the output.
    unsafe fn push_resolution(&self, ctx: *mut c_void, row: Resolution) {
        if self.has_resolved_calls && !self.caller.is_null() {
            // SAFETY: C copies the initialized row before the local value drops.
            unsafe {
                ffi_output::written(&row, 1);
                cbm_rust_output_push_resolution(ctx, &row);
            }
        }
    }
}

/// # Safety
/// The context stays live. Non-null output pointers must be writable.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_map_source_range(
    ctx: *const c_void,
    start: u32,
    end: u32,
    mapped_start: *mut u32,
    mapped_end: *mut u32,
) -> bool {
    if ctx.is_null()
        || mapped_start.is_null()
        || mapped_end.is_null()
        || end <= start
    {
        return false;
    }
    // SAFETY: The caller lends the context and both output slots.
    unsafe {
        let map = cbm_rust_output_map(ctx);
        if map.active {
            if start < map.synthetic_start || end > map.synthetic_end {
                return false;
            }
            ffi_output::write(
                mapped_start,
                map.original_start.wrapping_add(start - map.synthetic_start),
            );
            ffi_output::write(
                mapped_end,
                map.original_start.wrapping_add(end - map.synthetic_start),
            );
            return *mapped_end > *mapped_start;
        }
        if map.source != map.original_source {
            return false;
        }
        ffi_output::write(mapped_start, start);
        ffi_output::write(mapped_end, end);
        true
    }
}

/// # Safety
/// The context and any non-null callee string belong to the live resolution.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_inject_synthetic_call(
    ctx: *mut c_void,
    callee: Name,
) {
    if ctx.is_null() || callee.is_null() {
        return;
    }
    // SAFETY: Both resources are borrowed for this call.
    unsafe {
        cbm_rust_output_view(ctx).inject_carrier(ctx, CStr::from_ptr(callee))
    };
}

/// # Safety
/// The caller lends a live context and non-null C strings for the duration
/// of the lookup, plus exclusive access to its synthetic call array.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_ensure_macro_carrier(
    ctx: *mut c_void,
    name: Name,
    callee: Name,
) {
    if ctx.is_null() || name.is_null() || callee.is_null() {
        return;
    }
    // SAFETY: The strings and context remain live through the lookup and append.
    unsafe {
        let output = cbm_rust_output_view(ctx);
        if output.synthetic_count < 0
            || output.caller.is_null()
            || !cbm_rust_output_is_keyword(name)
            || !output.has_site()
        {
            return;
        }
        let caller = CStr::from_ptr(output.caller);
        let name = CStr::from_ptr(name);
        let callee = CStr::from_ptr(callee);
        let short = CStr::from_ptr(leaf(callee));
        for index in 0..output.synthetic_count {
            let old = cbm_rust_output_carrier(ctx, index);
            if old.site_start != output.site_start
                || old.site_end != output.site_end
                || old.caller.is_null()
                || old.name.is_null()
                || CStr::from_ptr(old.caller) != caller
            {
                continue;
            }
            let old_name = CStr::from_ptr(old.name);
            if old_name == name || old_name == short {
                ffi_output::write(old.must_resolve, true);
                return;
            }
        }
        output.inject_carrier(ctx, callee);
    }
}

/// # Safety
/// The context and any non-null strings stay live as long as the output list.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_emit_resolved(
    ctx: *mut c_void,
    callee: Name,
    strategy: Name,
    confidence: f32,
    reason: Name,
) {
    if ctx.is_null() || callee.is_null() {
        return;
    }
    // SAFETY: The context lends writable output lists and live strings.
    unsafe {
        cbm_rust_output_view(ctx).emit_resolved(
            ctx,
            CStr::from_ptr(callee),
            strategy,
            confidence,
            reason,
        );
    }
}

/// # Safety
/// The caller lends a live context and the resolved operator's arena-owned name.
pub(super) unsafe fn emit_operator(
    ctx: *mut c_void,
    callee: &CStr,
    range: Option<(u32, u32)>,
    inject_calls: c_int,
) {
    // SAFETY: The context owns both outputs and the callee stays live.
    unsafe {
        let mut output = cbm_rust_output_view(ctx);
        (output.site_start, output.site_end) = range.unwrap_or_default();
        output.emit_resolved(
            ctx,
            callee,
            ffi_output::c_str(c"lsp_operator_trait"),
            0.88,
            std::ptr::null(),
        );
        if range.is_some() && inject_calls == 0 {
            output.inject_carrier(ctx, callee);
        }
    }
}

/// # Safety
/// The context and any non-null strings stay live as long as the output list.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_emit_unresolved(
    ctx: *mut c_void,
    expression: Name,
    reason: Name,
) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: The context lends writable output lists and live strings.
    unsafe {
        let output = cbm_rust_output_view(ctx);
        output.push_resolution(
            ctx,
            Resolution {
                caller: output.caller,
                callee: if expression.is_null() {
                    c"?".as_ptr()
                } else {
                    expression
                },
                strategy: c"lsp_unresolved".as_ptr(),
                reason,
                confidence: 0.0,
                kind: 0,
                site_start: output.site_start,
                site_end: output.site_end,
            },
        );
    }
}

/// # Safety
/// The context and any non-null strings stay live as long as the output list.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_emit_reference(
    ctx: *mut c_void,
    callee: Name,
    reason: Name,
    start: u32,
    end: u32,
    confidence: f32,
) {
    // SAFETY: C calls this with a live context after checking the reference target.
    unsafe {
        let output = cbm_rust_output_view(ctx);
        output.push_resolution(
            ctx,
            Resolution {
                caller: output.caller,
                callee,
                strategy: c"lsp_callable_value_reference".as_ptr(),
                reason,
                confidence,
                kind: 1,
                site_start: start,
                site_end: end,
            },
        );
    }
}
