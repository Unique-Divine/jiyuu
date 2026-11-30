//! Choose the graph nodes that represent C# declarations in a lookup context.

use super::member_candidates::{MemberRef, Spans};
use super::{Context, GRAPH_GAP, NONE, Resolution, TEST_ONLY, UNRESOLVED};
use crate::{ffi_output, native_graph_buffer::Node};
use std::ffi::{CStr, c_char, c_int};
use std::{ptr, slice};

const TEST: u8 = 1;
const STUB: u8 = 2;
const NO_NODE: u8 = 4;
const MAX_OVERLOADS: usize = 256;
const SHARED_AMBIGUITY: c_int = 1;
const FLAVOURS_AMBIGUITY: c_int = 3;
const LIMIT_AMBIGUITY: c_int = 5;

#[repr(C)]
pub(in crate::csharp_doc_links) struct Bind {
    pub(in crate::csharp_doc_links) file: c_int,
    pub(in crate::csharp_doc_links) declaration: c_int,
    pub(in crate::csharp_doc_links) class: u8,
}

#[repr(C)]
pub(in crate::csharp_doc_links) struct Full {
    pub(in crate::csharp_doc_links) unit: c_int,
    pub(in crate::csharp_doc_links) file: c_int,
    pub(in crate::csharp_doc_links) declaration: c_int,
}

#[repr(C)]
struct Definitions {
    binds: *const Bind,
    bind_count: c_int,
    full: *const Full,
    full_count: c_int,
    units: *const c_int,
    unit_count: c_int,
    full_units: c_int,
    product_full_units: c_int,
    twin: c_int,
    stub: c_int,
    shared_parts: bool,
    joined: bool,
}

#[repr(C)]
struct File {
    path: *const c_char,
    unit: c_int,
    test: bool,
}

#[repr(C)]
struct DeclarationApi {
    entity: unsafe extern "C" fn(*const Context, c_int) -> Definitions,
    file: unsafe extern "C" fn(*const Context, c_int) -> File,
    type_node: unsafe extern "C" fn(*const Context, c_int, c_int) -> *const Node,
    member_node:
        unsafe extern "C" fn(*const Context, *const MemberRef) -> *const Node,
    member_spans: unsafe extern "C" fn(
        *const Context,
        c_int,
        *const c_char,
        c_int,
        *const c_char,
    ) -> Spans,
}

struct Selection<'a> {
    api: &'a DeclarationApi,
    context: &'a Context,
}

// The C index uses null for empty declaration tables.
unsafe fn rows<'a, T>(start: *const T, count: c_int) -> &'a [T] {
    if count == 0 {
        &[]
    } else {
        // SAFETY: The caller projects an initialized table from the live index.
        unsafe { slice::from_raw_parts(start, count as usize) }
    }
}

fn shared_directory_prefix(left: &[u8], right: &[u8]) -> usize {
    left.split_inclusive(|&byte| byte == b'/')
        .zip(right.split_inclusive(|&byte| byte == b'/'))
        .take_while(|(left, right)| left == right && left.ends_with(b"/"))
        .map(|(part, _)| part.len())
        .sum()
}

fn edge(node: *const Node, exact: bool) -> Resolution {
    Resolution {
        node,
        exact,
        ..Resolution::default()
    }
}

impl Selection<'_> {
    fn definitions(&self, entity: c_int) -> Definitions {
        unsafe { (self.api.entity)(self.context, entity) }
    }

    fn file(&self, file: c_int) -> File {
        unsafe { (self.api.file)(self.context, file) }
    }

    fn path(&self, file: c_int) -> &[u8] {
        // SAFETY: Paths are NUL-terminated and live with the index.
        unsafe { CStr::from_ptr(self.file(file).path) }.to_bytes()
    }

    fn type_node(&self, file: c_int, declaration: c_int) -> *const Node {
        unsafe { (self.api.type_node)(self.context, file, declaration) }
    }

    fn nearer(&self, left: c_int, right: c_int) -> bool {
        let source = self.context.file_index;
        if (left == source) != (right == source) {
            return left == source;
        }
        let path = self.path(source);
        let left_prefix = shared_directory_prefix(self.path(left), path);
        let right_prefix = shared_directory_prefix(self.path(right), path);
        left_prefix > right_prefix
            || (left_prefix == right_prefix && left < right)
    }

    fn nearest<'a>(&self, binds: &'a [Bind]) -> &'a Bind {
        let source = self.context.file_index;
        let at = binds.partition_point(|row| row.file < source);
        if let Some(same_file) = binds.get(at).filter(|row| row.file == source) {
            return same_file;
        }
        let path = self.path(source);
        let prefix = binds[..at]
            .last()
            .into_iter()
            .chain(binds.get(at))
            .map(|row| shared_directory_prefix(self.path(row.file), path))
            .max()
            .unwrap_or(0);
        let first = binds[..at]
            .partition_point(|row| self.path(row.file) < &path[..prefix]);
        &binds[first]
    }

    fn class_node(&self, definitions: &Definitions, stub: bool) -> *const Node {
        // SAFETY: The definitions project the entity's initialized binding rows.
        let binds = unsafe { rows(definitions.binds, definitions.bind_count) };
        let tests = if self.context.product { 0 } else { TEST };
        let mut best: Option<&Bind> = None;
        for test in 0..=tests {
            let class = test | if stub { STUB } else { 0 };
            let start = binds.partition_point(|bind| bind.class < class);
            let end = start
                + binds[start..].partition_point(|bind| bind.class == class);
            if start < end {
                let candidate = self.nearest(&binds[start..end]);
                if best.is_none_or(|best| self.nearer(candidate.file, best.file))
                {
                    best = Some(candidate);
                }
            }
        }
        best.map_or(ptr::null(), |row| self.type_node(row.file, row.declaration))
    }

    fn declared_in_view(&self, definitions: &Definitions) -> bool {
        // SAFETY: The definitions project the entity's initialized binding rows.
        let binds = unsafe { rows(definitions.binds, definitions.bind_count) };
        if !self.context.product {
            return !binds.is_empty();
        }
        [0, STUB, NO_NODE, STUB | NO_NODE].into_iter().any(|class| {
            let start = binds.partition_point(|bind| bind.class < class);
            binds.get(start).is_some_and(|bind| bind.class == class)
        })
    }

    fn own_complete_declaration(
        &self,
        definitions: &Definitions,
    ) -> Result<*const Node, c_int> {
        // SAFETY: Complete declarations are sorted by unit and fully initialized.
        let full = unsafe { rows(definitions.full, definitions.full_count) };
        let unit = self.context.unit;
        let start = full.partition_point(|row| row.unit < unit);
        let end = start + full[start..].partition_point(|row| row.unit == unit);
        if end - start > MAX_OVERLOADS {
            return Err(LIMIT_AMBIGUITY);
        }
        let mut best: Option<(&Full, *const Node)> = None;
        for row in &full[start..end] {
            if self.context.product && self.file(row.file).test {
                continue;
            }
            let node = self.type_node(row.file, row.declaration);
            if best.is_none_or(|(best, best_node)| {
                (!node.is_null() && best_node.is_null())
                    || (node.is_null() == best_node.is_null()
                        && self.nearer(row.file, best.file))
            }) {
                best = Some((row, node));
            }
        }
        best.map(|(_, node)| node).ok_or(FLAVOURS_AMBIGUITY)
    }

    fn implementation(
        &self,
        definitions: &Definitions,
    ) -> Result<*const Node, c_int> {
        let full_units = if self.context.product {
            definitions.product_full_units
        } else {
            definitions.full_units
        };
        if full_units >= 2 {
            return self.own_complete_declaration(definitions);
        }
        if definitions.shared_parts && definitions.unit_count >= 2 {
            // SAFETY: The entity's unit list is initialized and sorted.
            let units =
                unsafe { rows(definitions.units, definitions.unit_count) };
            if units.binary_search(&self.context.unit).is_err() {
                return Err(SHARED_AMBIGUITY);
            }
        }
        Ok(self.class_node(definitions, false))
    }

    fn type_target(&self, entity: c_int, exact: bool) -> Resolution {
        let own = self.definitions(entity);
        let twin = (own.twin >= 0).then(|| self.definitions(own.twin));
        let view = std::iter::once(&own).chain(twin.as_ref());
        let mut in_view = false;
        for (index, definitions) in view.clone().enumerate() {
            match self.implementation(definitions) {
                Ok(node) if !node.is_null() => {
                    return edge(node, exact && !(index > 0 && own.joined));
                }
                Ok(_) => in_view = in_view || self.declared_in_view(definitions),
                Err(why) => return Resolution::ambiguous(why),
            }
        }
        for definitions in view {
            let node = self.class_node(definitions, true);
            if !node.is_null() {
                return edge(node, exact);
            }
        }
        if own.stub > NONE {
            let node = self.class_node(&self.definitions(own.stub), true);
            if !node.is_null() {
                return edge(node, false);
            }
        }
        Resolution::unresolved(if in_view { GRAPH_GAP } else { TEST_ONLY })
    }

    fn visible_members(
        &self,
        members: *const MemberRef,
        spans: Spans,
    ) -> impl Iterator<Item = &MemberRef> {
        spans
            .indices()
            .map(move |index| {
                // SAFETY: The ranges come from the index's member reference table.
                unsafe { &*members.add(index) }
            })
            .filter(move |row| !self.context.product || row.class & TEST == 0)
    }

    fn member_target(
        &self,
        members: *const MemberRef,
        spans: Spans,
        exact: bool,
        entity: c_int,
    ) -> Resolution {
        if spans.total as usize > MAX_OVERLOADS {
            return Resolution::ambiguous(LIMIT_AMBIGUITY);
        }
        let mut first = NONE;
        let mut visible = false;
        let mut own = false;
        let mut several = false;
        for row in self.visible_members(members, spans) {
            visible = true;
            if row.class & STUB == 0 {
                let unit = self.file(row.file).unit;
                own |= unit == self.context.unit;
                several |= first >= 0 && first != unit;
                if first < 0 {
                    first = unit;
                }
            }
        }
        if !visible {
            return Resolution::unresolved(TEST_ONLY);
        }
        if several && !own {
            return Resolution::ambiguous(FLAVOURS_AMBIGUITY);
        }
        let mut best: [Option<&MemberRef>; 2] = [None, None];
        for row in self.visible_members(members, spans) {
            let stub = row.class & STUB != 0;
            if row.class & NO_NODE != 0
                || (!stub
                    && several
                    && self.file(row.file).unit != self.context.unit)
            {
                continue;
            }
            let slot = &mut best[usize::from(stub)];
            if slot.is_none_or(|best| self.nearer(row.file, best.file)) {
                *slot = Some(row);
            }
        }
        let Some(row) = best[0].or(best[1]) else {
            return Resolution::unresolved(GRAPH_GAP);
        };
        let through_join = entity >= 0
            && self.definitions(entity).joined
            && row.entity != entity;
        let node = unsafe { (self.api.member_node)(self.context, row) };
        edge(node, exact && !through_join)
    }

    fn signature_target(
        &self,
        members: *const MemberRef,
        input: &SignatureTarget,
    ) -> Resolution {
        let spans = |entity| unsafe {
            (self.api.member_spans)(
                self.context,
                entity,
                input.name,
                input.group,
                input.signature,
            )
        };
        let result = self.member_target(
            members,
            spans(input.entity),
            input.exact,
            input.entity,
        );
        if result.status == UNRESOLVED && result.reason == GRAPH_GAP {
            let stub = self.definitions(input.entity).stub;
            if stub >= 0 {
                let stub_result =
                    self.member_target(members, spans(stub), false, NONE);
                if stub_result.status == 0 {
                    return stub_result;
                }
            }
        }
        result
    }
}

#[repr(C)]
struct SignatureTarget {
    entity: c_int,
    name: *const c_char,
    group: c_int,
    signature: *const c_char,
    exact: bool,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_type_target(
    api: *const DeclarationApi,
    context: *const Context,
    entity: c_int,
    exact: bool,
    out: *mut Resolution,
) {
    // SAFETY: The lookup context, declaration callbacks and output live through the call.
    let selection = unsafe {
        Selection {
            api: &*api,
            context: &*context,
        }
    };
    let result = selection.type_target(entity, exact);
    unsafe { ffi_output::write(out, result) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_member_target(
    api: *const DeclarationApi,
    context: *const Context,
    members: *const MemberRef,
    spans: *const Spans,
    exact: bool,
    entity: c_int,
    out: *mut Resolution,
) {
    // SAFETY: The member ranges refer to the live index's member table.
    let selection = unsafe {
        Selection {
            api: &*api,
            context: &*context,
        }
    };
    let result =
        selection.member_target(members, unsafe { *spans }, exact, entity);
    unsafe { ffi_output::write(out, result) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_signature_target(
    api: *const DeclarationApi,
    context: *const Context,
    members: *const MemberRef,
    input: *const SignatureTarget,
    out: *mut Resolution,
) {
    // SAFETY: All index rows, signature inputs and the output live through the call.
    let selection = unsafe {
        Selection {
            api: &*api,
            context: &*context,
        }
    };
    let result = selection.signature_target(members, unsafe { &*input });
    unsafe { ffi_output::write(out, result) };
}
