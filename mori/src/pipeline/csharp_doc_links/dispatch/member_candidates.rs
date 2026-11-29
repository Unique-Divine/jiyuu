//! Choose the member group and signature a C# documentation reference names.

use super::{
    Context, MEMBER_INVISIBLE, MEMBER_RESOLVED, Query, Reference, Resolution,
    Use, Where,
};
use crate::ffi_output;
use std::ffi::{CStr, c_char, c_int};

const MAX_OVERLOADS: c_int = 256;
const NO_MEMBER: c_int = 0;
const NAMED_VISIBLE: c_int = 1;
const NAMED_INVISIBLE: c_int = 2;
const MISMATCH: c_int = 2;
const SCOPE_AMBIGUITY: c_int = 0;
const LIMIT_AMBIGUITY: c_int = 5;
const TEST: u8 = 1;
const SPECIAL: u8 = 2;
const EXACT: c_int = 2;
const UNKNOWN: c_int = 1;

#[repr(C)]
#[derive(Clone, Copy)]
pub(in crate::csharp_doc_links) struct MemberRef {
    pub(in crate::csharp_doc_links) entity: c_int,
    pub(in crate::csharp_doc_links) file: c_int,
    pub(in crate::csharp_doc_links) index: c_int,
    pub(in crate::csharp_doc_links) group: u8,
    pub(in crate::csharp_doc_links) class: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(in crate::csharp_doc_links) struct Spans {
    pub(in crate::csharp_doc_links) low: [c_int; 2],
    pub(in crate::csharp_doc_links) high: [c_int; 2],
    pub(in crate::csharp_doc_links) count: c_int,
    pub(in crate::csharp_doc_links) total: c_int,
}

impl Spans {
    pub(in crate::csharp_doc_links) fn indices(
        self,
    ) -> impl Iterator<Item = usize> {
        (0..self.count as usize)
            .flat_map(move |i| self.low[i] as usize..self.high[i] as usize)
    }
}

#[repr(C)]
struct MemberInfo {
    signature: *const c_char,
    arity: c_int,
    kind: u8,
    is_static: bool,
}

impl MemberInfo {
    fn viable(&self, row: &MemberRef, query: &Query) -> bool {
        if row.group == SPECIAL || (query.kind != 0 && self.kind != query.kind) {
            return false;
        }
        if query.constructors {
            return self.kind == b'c' && self.is_static == query.statics;
        }
        if query.statics && !self.is_static {
            return false;
        }
        query.arity <= 0 || (self.kind == b'c' && self.arity == query.arity)
    }
}

#[repr(C)]
struct MemberApi {
    definition:
        unsafe extern "C" fn(*const Context, *const MemberRef) -> MemberInfo,
    fit: unsafe extern "C" fn(
        *const Context,
        *const Reference,
        Where,
        *const MemberRef,
    ) -> c_int,
    bind: unsafe extern "C" fn(
        *const Context,
        c_int,
        *const c_char,
        c_int,
        *const c_char,
        bool,
    ) -> Resolution,
    signature_spans: unsafe extern "C" fn(
        *const Context,
        c_int,
        *const c_char,
        c_int,
        *const c_char,
    ) -> Spans,
    bind_spans: unsafe extern "C" fn(
        *const Context,
        *const Spans,
        bool,
        c_int,
    ) -> Resolution,
    bind_written: Option<
        unsafe extern "C" fn(
            *const Context,
            c_int,
            *const Query,
            *const Use,
        ) -> Resolution,
    >,
}

#[repr(C)]
struct MemberInput {
    members: *const MemberRef,
    spans: Spans,
    entity: c_int,
    query: *const Query,
    usage: *const Use,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Decision {
    state: c_int,
    resolution: Resolution,
    visits: u64,
}

#[derive(Default)]
struct Side<'a> {
    first: Option<(&'a CStr, c_int)>,
    many: bool,
}

impl Side<'_> {
    fn add(&mut self, member: &MemberInfo) {
        let signature = if member.signature.is_null() {
            c""
        } else {
            // SAFETY: Callable signatures are NUL-terminated strings in the arena.
            unsafe { CStr::from_ptr(member.signature) }
        };
        let signature = (signature, member.arity);
        if let Some(first) = self.first {
            self.many |= first != signature;
        } else {
            self.first = Some(signature);
        }
    }
}

struct Candidates<'a> {
    api: &'a MemberApi,
    context: &'a Context,
    input: &'a MemberInput,
    query: &'a Query,
    visits: u64,
    invisible: bool,
}

impl Candidates<'_> {
    fn member(&mut self, index: usize) -> Option<(&MemberRef, MemberInfo)> {
        self.visits += 1;
        // SAFETY: The index publishes ranges within the member reference array.
        let row = unsafe { &*self.input.members.add(index) };
        let member = unsafe { (self.api.definition)(self.context, row) };
        if !member.viable(row, self.query) {
            return None;
        }
        if self.context.product && row.class & TEST != 0 {
            self.invisible = true;
            return None;
        }
        Some((row, member))
    }

    fn named(&mut self) -> c_int {
        if self.input.spans.total > MAX_OVERLOADS
            || self
                .input
                .spans
                .indices()
                .any(|index| self.member(index).is_some())
        {
            NAMED_VISIBLE
        } else if self.invisible {
            NAMED_INVISIBLE
        } else {
            NO_MEMBER
        }
    }

    fn bind(&self, signature: &CStr, group: c_int, exact: bool) -> Resolution {
        unsafe {
            (self.api.bind)(
                self.context,
                self.input.entity,
                self.query.name,
                group,
                signature.as_ptr(),
                exact,
            )
        }
    }

    fn plain(&mut self, exact: bool) -> Option<Resolution> {
        let mut plain = Side::default();
        let mut generic = Side::default();
        let mut values = false;
        for index in self.input.spans.indices() {
            let Some((_, member)) = self.member(index) else {
                continue;
            };
            if member.kind != b'c' {
                values = true;
            } else if member.arity > 0 {
                generic.add(&member);
            } else {
                plain.add(&member);
            }
        }
        let calls = if plain.first.is_some() {
            plain
        } else {
            generic
        };
        if (calls.first.is_some() && values) || calls.many {
            return Some(Resolution::ambiguous(SCOPE_AMBIGUITY));
        }
        if values {
            return Some(self.bind(c"", 0, exact));
        }
        calls
            .first
            .map(|(signature, _)| self.bind(signature, 1, exact))
    }

    fn signed(&mut self, usage: &Use) -> (bool, Option<Resolution>) {
        let mut named = false;
        let fit = self.api.fit;
        let context = self.context;
        for pass in [EXACT, UNKNOWN] {
            let mut plain = Side::default();
            let mut generic = Side::default();
            for index in self.input.spans.indices() {
                let Some((row, member)) = self.member(index) else {
                    continue;
                };
                named = true;
                if member.kind == b'c'
                    && unsafe {
                        fit(context, usage.reference, usage.position, row)
                    } == pass
                {
                    let side = if member.arity > 0 {
                        &mut generic
                    } else {
                        &mut plain
                    };
                    side.add(&member);
                }
            }
            let calls = if plain.first.is_some() {
                plain
            } else {
                generic
            };
            if let Some((signature, _)) = calls.first {
                let result = if calls.many {
                    Resolution::ambiguous(SCOPE_AMBIGUITY)
                } else {
                    self.bind(signature, 1, usage.exact)
                };
                return (named, Some(result));
            }
        }
        (named, None)
    }

    fn bounded(&self, usage: &Use) -> Resolution {
        if !usage.has_params {
            return Resolution::ambiguous(LIMIT_AMBIGUITY);
        }
        let entity = self.input.entity;
        if let Some(legacy) = self.api.bind_written {
            return unsafe {
                legacy(self.context, entity, self.query, self.input.usage)
            };
        }
        // SAFETY: The parsed reference borrows a live NUL-terminated signature.
        let (reference, query) = unsafe { (&*usage.reference, &*self.query) };
        let spans = unsafe {
            (self.api.signature_spans)(
                self.context,
                entity,
                query.name,
                1,
                reference.signature.as_ptr().cast(),
            )
        };
        if spans.total == 0 || reference.unknown_signature {
            return Resolution::ambiguous(LIMIT_AMBIGUITY);
        }
        unsafe {
            ffi_output::written(&raw const spans, 1);
            (self.api.bind_spans)(self.context, &spans, usage.exact, entity)
        }
    }

    fn choose(&mut self) -> Decision {
        // SAFETY: The caller's reference use lives for the call.
        let usage = unsafe { &*self.input.usage };
        let (named, resolution) = if self.input.spans.total == 0 {
            (false, None)
        } else if self.input.spans.total > MAX_OVERLOADS {
            let result = self.bounded(usage);
            (false, Some(result))
        } else if usage.has_params {
            self.signed(usage)
        } else {
            (false, self.plain(usage.exact))
        };
        let state = if resolution.is_some() {
            MEMBER_RESOLVED
        } else if named {
            MISMATCH
        } else if self.invisible {
            MEMBER_INVISIBLE
        } else {
            NO_MEMBER
        };
        Decision {
            state,
            resolution: resolution.unwrap_or_default(),
            visits: self.visits,
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_choose_member(
    api: *const MemberApi,
    context: *const Context,
    input: *const MemberInput,
    out: *mut Decision,
) {
    // SAFETY: The resolver provides its live lookup context, query, member
    // ranges, and output space. No borrowed data escapes the call.
    let (api, context, input) = unsafe { (&*api, &*context, &*input) };
    let mut candidates = Candidates {
        api,
        context,
        input,
        query: unsafe { &*input.query },
        visits: 0,
        invisible: false,
    };
    let decision = candidates.choose();
    unsafe { ffi_output::write(out, decision) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_named_member(
    api: *const MemberApi,
    context: *const Context,
    input: *const MemberInput,
    visits: *mut u64,
) -> c_int {
    // SAFETY: The caller supplies its live queries and ranges. Only the
    // signature selector reads the use, which is absent from a name query.
    let (api, context, input) = unsafe { (&*api, &*context, &*input) };
    let mut candidates = Candidates {
        api,
        context,
        input,
        query: unsafe { &*input.query },
        visits: 0,
        invisible: false,
    };
    let result = candidates.named();
    unsafe { ffi_output::write(visits, candidates.visits) };
    result
}
