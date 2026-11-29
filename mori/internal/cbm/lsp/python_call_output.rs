//! Publish Python invocations and callable references into the native result array.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::ffi_output;
use crate::native_tree::RawNode;
use crate::native_type_registry::Arena;
use crate::node_helpers::cbm_arena_strndup;

type Name = *const c_char;

const INVOCATION: c_int = 0;
const CALL_REFERENCE: c_int = 1;
const DEDUP_WINDOW: c_int = 256;

#[repr(C)]
#[derive(Clone, Copy)]
struct ResolvedCall {
    caller: Name,
    callee: Name,
    strategy: Name,
    confidence: f32,
    reason: Name,
    kind: c_int,
    start: u32,
    end: u32,
    source_origin: c_int,
    signature: Name,
}

#[repr(C)]
struct Calls {
    items: *mut ResolvedCall,
    count: c_int,
    capacity: c_int,
}

type Push = unsafe extern "C" fn(*mut Calls, *mut Arena, ResolvedCall);

unsafe fn copy(arena: *mut Arena, text: Name) -> Name {
    if text.is_null() {
        return ptr::null();
    }
    // SAFETY: Callers supply a live native string and arena.
    unsafe {
        cbm_arena_strndup(
            arena.cast(),
            text,
            CStr::from_ptr(text).to_bytes().len(),
        )
    }
}

struct Site {
    caller: Name,
    callee: Name,
    start: u32,
    end: u32,
}

impl Site {
    unsafe fn matches(&self, row: &ResolvedCall, kind: c_int) -> bool {
        // SAFETY: The current site and initialized rows lend C strings for the comparison.
        unsafe {
            row.kind == kind
                && row.start == self.start
                && row.end == self.end
                && !row.caller.is_null()
                && !row.callee.is_null()
                && CStr::from_ptr(row.caller) == CStr::from_ptr(self.caller)
                && CStr::from_ptr(row.callee) == CStr::from_ptr(self.callee)
        }
    }

    unsafe fn row(
        &self,
        arena: *mut Arena,
        kind: c_int,
        strategy: Name,
        confidence: f32,
        reason: Name,
    ) -> ResolvedCall {
        ResolvedCall {
            caller: self.caller,
            // SAFETY: The site and arena remain live.
            callee: unsafe { copy(arena, self.callee) },
            strategy,
            confidence,
            reason,
            kind,
            start: self.start,
            end: self.end,
            source_origin: 0,
            signature: ptr::null(),
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_emit_invocation(
    calls: *mut Calls,
    arena: *mut Arena,
    caller: Name,
    callee: Name,
    strategy: Name,
    confidence: f32,
    reason: Name,
    start: u32,
    end: u32,
    push: Push,
) {
    if calls.is_null() || caller.is_null() || callee.is_null() {
        return;
    }
    let site = Site {
        caller,
        callee,
        start,
        end,
    };
    // SAFETY: The host owns the initialized native call array and the live arena.
    unsafe {
        let begin = ((*calls).count - DEDUP_WINDOW).max(0);
        for index in begin..(*calls).count {
            let row = &mut *(*calls).items.add(index as usize);
            if site.matches(row, INVOCATION) {
                if confidence > row.confidence {
                    ffi_output::write(&raw mut row.confidence, confidence);
                    ffi_output::write(&raw mut row.strategy, strategy);
                    ffi_output::write(&raw mut row.reason, copy(arena, reason));
                }
                return;
            }
        }
        let mut row =
            site.row(arena, INVOCATION, strategy, confidence, ptr::null());
        row.reason = copy(arena, reason);
        push(calls, arena, row);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_emit_reference(
    calls: *mut Calls,
    arena: *mut Arena,
    caller: Name,
    callee: Name,
    source_name: Name,
    strategy: Name,
    start: u32,
    end: u32,
    unresolved: bool,
    push: Push,
) {
    if calls.is_null() || caller.is_null() || callee.is_null() {
        return;
    }
    let site = Site {
        caller,
        callee,
        start,
        end,
    };
    // SAFETY: The host owns the initialized native call array and the live arena.
    unsafe {
        if unresolved {
            push(
                calls,
                arena,
                site.row(
                    arena,
                    CALL_REFERENCE,
                    c"lsp_unresolved".as_ptr(),
                    0.0,
                    c"callable_value_not_in_registry".as_ptr(),
                ),
            );
            return;
        }
        for index in (0..(*calls).count).rev() {
            let row = &*(*calls).items.add(index as usize);
            if site.matches(row, CALL_REFERENCE) {
                return;
            }
        }
        let strategy = if strategy.is_null() {
            c"lsp_callable_value_reference".as_ptr()
        } else {
            strategy
        };
        let mut row =
            site.row(arena, CALL_REFERENCE, strategy, 0.97, ptr::null());
        let target = CStr::from_ptr(callee).to_bytes();
        let leaf = target.rsplit(|&byte| byte == b'.').next().unwrap_or(target);
        if !source_name.is_null()
            && CStr::from_ptr(source_name).to_bytes() != leaf
        {
            row.reason = copy(arena, source_name);
        }
        push(calls, arena, row);
    }
}

const PROPERTY: c_int = 1 << 0;
const CLASS_METHOD: c_int = 1 << 1;
const STATIC_METHOD: c_int = 1 << 2;
const ABSTRACT_METHOD: c_int = 1 << 3;
const OVERLOAD: c_int = 1 << 4;
const FINAL: c_int = 1 << 7;
const AMBIGUOUS_BINDING: c_int = 1 << 10;

unsafe extern "C" {
    fn isspace(character: c_int) -> c_int;
}

fn whitespace(byte: u8) -> bool {
    // SAFETY: isspace accepts every unsigned char value.
    unsafe { isspace(c_int::from(byte)) != 0 }
}

fn decorator_flag(raw: &[u8]) -> c_int {
    let start = raw
        .iter()
        .position(|&byte| byte != b'@' && !whitespace(byte))
        .unwrap_or(raw.len());
    let spelling = &raw[start..];
    let end = spelling
        .iter()
        .position(|&byte| byte == b'(' || whitespace(byte))
        .unwrap_or(spelling.len());
    let leaf = spelling[..end]
        .rsplit(|&byte| byte == b'.')
        .next()
        .unwrap_or_default();
    match leaf {
        b"property" => PROPERTY,
        b"classmethod" => CLASS_METHOD,
        b"staticmethod" => STATIC_METHOD,
        b"abstractmethod" => ABSTRACT_METHOD,
        b"overload" => OVERLOAD,
        b"final" => FINAL,
        _ => 0,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_decorator_flags(
    mut decorators: *const Name,
) -> c_int {
    let mut flags = 0;
    if decorators.is_null() {
        return flags;
    }
    // SAFETY: The function row lends its NULL-terminated decorator list.
    unsafe {
        while !decorators.read().is_null() {
            flags |=
                decorator_flag(CStr::from_ptr(decorators.read()).to_bytes());
            decorators = decorators.add(1);
        }
    }
    flags
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_exact_callable_value(
    qualified: Name,
    flags: c_int,
    decorators: *const Name,
) -> bool {
    !qualified.is_null()
        && flags & (PROPERTY | OVERLOAD | AMBIGUOUS_BINDING) == 0
        // SAFETY: The native function row lends a terminated decorator list when present.
        && (decorators.is_null() || unsafe { decorators.read().is_null() })
}

#[repr(C)]
struct FunctionName {
    qualified: Name,
    row: c_int,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_mark_ambiguous_bindings(
    registry: *mut c_void,
    functions: c_int,
    sorted: *const FunctionName,
    sorted_count: c_int,
    sorted_upto: c_int,
    mark: unsafe extern "C" fn(*mut c_void, c_int),
) {
    if functions <= 1 {
        return;
    }
    // SAFETY: The native registry lends its QN order and applies marks to its own rows.
    unsafe {
        if sorted.is_null() || sorted_upto != functions {
            for row in 0..functions {
                mark(registry, row);
            }
            return;
        }
        if sorted_count <= 0 {
            return;
        }
        let sorted = std::slice::from_raw_parts(sorted, sorted_count as usize);
        for group in sorted.chunk_by(|left, right| {
            CStr::from_ptr(left.qualified) == CStr::from_ptr(right.qualified)
        }) {
            if group.len() > 1 {
                for entry in group {
                    mark(registry, entry.row);
                }
            }
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DunderSite {
    start: u32,
    end: u32,
    line: c_int,
}

#[repr(C)]
struct Carriers {
    items: *mut c_void,
    count: c_int,
    capacity: c_int,
}

#[repr(C)]
struct Carrier {
    caller: Name,
    callee: Name,
    start: u32,
    end: u32,
}

type DunderContext = *mut c_void;
type DunderLookup = unsafe extern "C" fn(DunderContext, Name, Name) -> Name;
type DunderEmit =
    unsafe extern "C" fn(DunderContext, Name, Name, f32, Name, DunderSite);

#[repr(C)]
struct DunderNative {
    lookup: DunderLookup,
    qualify: DunderLookup,
    emit: DunderEmit,
    carrier: unsafe extern "C" fn(*const Carriers, c_int) -> Carrier,
    push:
        unsafe extern "C" fn(*mut Carriers, *mut Arena, Name, Name, DunderSite),
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_emit_dunder(
    context: DunderContext,
    arena: *mut Arena,
    carriers: *mut Carriers,
    caller: Name,
    receiver: Name,
    dunder: Name,
    site: DunderSite,
    native: *const DunderNative,
) {
    if receiver.is_null() || dunder.is_null() {
        return;
    }

    // SAFETY: The Python walk supplies live type names, the active context,
    // and initialized callbacks. Carriers, when provided, belong to that walk.
    unsafe {
        let native = &*native;
        let target = (native.lookup)(context, receiver, dunder);
        if target.is_null() {
            // Retain a source-exact candidate for the project registry to retry.
            let candidate = (native.qualify)(context, receiver, dunder);
            (native.emit)(
                context,
                candidate,
                c"lsp_unresolved".as_ptr(),
                0.0,
                c"operator_method_not_in_registry".as_ptr(),
                site,
            );
            return;
        }

        (native.emit)(
            context,
            target,
            c"lsp_operator_dunder".as_ptr(),
            0.85,
            ptr::null(),
            site,
        );
        if carriers.is_null() || arena.is_null() || caller.is_null() {
            return;
        }
        // Operators have no extractor call node. Their synthetic carriers
        // join the semantic rows by caller, dunder name, and exact site.
        for index in 0..(*carriers).count {
            let row = (native.carrier)(carriers, index);
            if row.start == site.start
                && row.end == site.end
                && !row.caller.is_null()
                && !row.callee.is_null()
                && CStr::from_ptr(row.caller) == CStr::from_ptr(caller)
                && CStr::from_ptr(row.callee) == CStr::from_ptr(dunder)
            {
                return;
            }
        }
        (native.push)(carriers, arena, caller, copy(arena, dunder), site);
    }
}

type Walk = unsafe extern "C" fn(*mut c_void, *const RawNode) -> c_int;

// Invocation dedup can modify previously published rows. Preserve exactly the
// same tail it can revisit, without allocating during rollback.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_walk_output_transaction(
    context: *mut c_void,
    resolved: *mut Calls,
    synthetic: *mut Carriers,
    root: *const RawNode,
    walk: Walk,
) {
    use std::mem::MaybeUninit;

    let mut saved =
        [MaybeUninit::<ResolvedCall>::uninit(); DEDUP_WINDOW as usize];
    let snapshot = saved.as_mut_ptr().cast::<ResolvedCall>();
    // SAFETY: The host keeps both output arrays and any former arena-backed
    // storage alive until the walk returns, even if a push grows an array.
    unsafe {
        let resolved_start = if resolved.is_null() {
            0
        } else {
            (*resolved).count
        };
        let synthetic_start = if synthetic.is_null() {
            0
        } else {
            (*synthetic).count
        };
        let tail_len = (resolved_start as usize).min(DEDUP_WINDOW as usize);
        let tail_start = resolved_start as usize - tail_len;
        let original = if tail_len == 0 {
            ptr::null_mut()
        } else {
            let tail = (*resolved).items.add(tail_start);
            ptr::copy_nonoverlapping(tail, snapshot, tail_len);
            tail
        };

        if walk(context, root) == 0 {
            return;
        }
        if tail_len != 0 {
            ptr::copy_nonoverlapping(snapshot, original, tail_len);
            ffi_output::written(original, tail_len);
            let current = (*resolved).items.add(tail_start);
            ptr::copy_nonoverlapping(snapshot, current, tail_len);
            ffi_output::written(current, tail_len);
        }
        if !resolved.is_null() {
            ffi_output::write(&raw mut (*resolved).count, resolved_start);
        }
        if !synthetic.is_null() {
            ffi_output::write(&raw mut (*synthetic).count, synthetic_start);
        }
    }
}
