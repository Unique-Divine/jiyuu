//! Read the cs1 scope records into the resolver's arena-owned tables.

pub(in crate::csharp_doc_links) mod files;
mod location;
pub(in crate::csharp_doc_links) mod namespaces;
pub(in crate::csharp_doc_links) mod node_binding;
mod rejected;
mod signature;
mod transactions;
mod validation;

use super::NAME_CAPACITY;
use crate::{ffi_output, native_graph_buffer::Node};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::{ptr, slice};

const NONE: c_int = -1;
const MAX_NEST: c_int = 64;

// These layouts match the scope rows in doc_links_cs.c.
#[repr(C)]
pub(super) struct UsingIndex {
    pub(super) aliases: *mut c_void,
    pub(super) alias_count: usize,
    namespaces: *mut c_void,
    namespace_count: usize,
    entities: *mut c_void,
    entity_count: usize,
    pub(super) ready: bool,
}

#[repr(C)]
#[derive(Default)]
pub(super) struct Region {
    pub(super) parent: c_int,
    pub(super) namespace: c_int,
    start: u32,
    end: u32,
    pub(super) using_start: c_int,
    pub(super) using_end: c_int,
    pub(super) index: UsingIndex,
    pub(super) open: bool,
}

impl Default for UsingIndex {
    fn default() -> Self {
        Self {
            aliases: ptr::null_mut(),
            alias_count: 0,
            namespaces: ptr::null_mut(),
            namespace_count: 0,
            entities: ptr::null_mut(),
            entity_count: 0,
            ready: false,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct Using {
    pub(super) region: c_int,
    pub(super) kind: u8,
    pub(super) global: bool,
    pub(super) alias: *const c_char,
    pub(super) target: *const c_char,
    pub(super) namespace: c_int,
    pub(super) entity: c_int,
    pub(super) joined: bool,
}

#[repr(C)]
#[derive(Default)]
pub(super) struct Type {
    pub(super) region: c_int,
    start: u32,
    end: u32,
    pub(super) kind: u8,
    pub(super) partial: bool,
    pub(super) incomplete: bool,
    owns_node: bool,
    pub(super) outer: c_int,
    depth: c_int,
    pub(super) name: *const c_char,
    bases: *const c_char,
    pub(super) arity: c_int,
    pub(super) entity: c_int,
    gid: c_int,
    pub(super) node: *const Node,
}

#[repr(C)]
#[derive(Default)]
pub(super) struct Member {
    start: u32,
    pub(super) owner: c_int,
    arity: c_int,
    pub(super) kind: u8,
    pub(super) explicit: bool,
    pub(super) is_static: bool,
    pub(super) name: *const c_char,
    pub(super) signature: *const c_char,
    params: c_int,
    pub(super) node: *const Node,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Span {
    from: u32,
    to: u32,
}

#[repr(C)]
struct TypeParameter {
    owner: c_int,
    position: c_int,
    name: *const c_char,
}

#[repr(C)]
struct Reader {
    work: *mut c_void,
    alloc: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
    declare_namespace:
        unsafe extern "C" fn(*mut c_void, c_int, *const c_char) -> c_int,
    quarantine: unsafe extern "C" fn(*mut c_void, *const c_char) -> bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Tables {
    regions: *mut Region,
    region_count: c_int,
    usings: *mut Using,
    using_count: c_int,
    types: *mut Type,
    type_count: c_int,
    members: *mut Member,
    member_count: c_int,
    unplaced: *mut Span,
    unplaced_count: c_int,
    type_parameters: *mut TypeParameter,
    type_parameter_count: c_int,
    members_by_start: *mut c_int,
}

struct Rows<T> {
    data: *mut T,
    len: usize,
    capacity: usize,
}

impl<T> Rows<T> {
    fn new(reader: &Reader, capacity: usize) -> Option<Self> {
        let size = capacity.checked_mul(size_of::<T>())?;
        // SAFETY: The reader allocates aligned storage in the index arena.
        let data = unsafe { (reader.alloc)(reader.work, size) }.cast::<T>();
        if data.is_null() {
            return None;
        }
        Some(Self {
            data,
            len: 0,
            capacity,
        })
    }

    fn push(&mut self, value: T) {
        assert!(self.len < self.capacity);
        // SAFETY: The row is within the allocation and has not been written.
        unsafe { self.data.add(self.len).write(value) };
        self.len += 1;
    }

    fn as_slice(&mut self) -> &mut [T] {
        // SAFETY: Only the initialized prefix is exposed. Rows never share storage.
        unsafe { slice::from_raw_parts_mut(self.data, self.len) }
    }

    fn publish(&self) -> *mut T {
        // SAFETY: Only the initialized prefix is returned to C.
        unsafe { ffi_output::written(self.data, self.len) };
        self.data
    }
}

// Parse byte slices of the input and store C strings in a single arena copy.
struct ScopeText<'a> {
    input: &'a [u8],
    strings: *mut u8,
}

impl<'a> ScopeText<'a> {
    fn new(reader: &Reader, blob: &'a CStr) -> Option<Self> {
        let input = blob.to_bytes();
        let size = input.len() + 1;
        // SAFETY: The allocation is independent of the caller's input string.
        let strings = unsafe { (reader.alloc)(reader.work, size) }.cast::<u8>();
        if strings.is_null() {
            return None;
        }
        // SAFETY: Both ranges contain size bytes, including the input's NUL.
        let storage = unsafe {
            ptr::copy_nonoverlapping(blob.as_ptr().cast(), strings, size);
            slice::from_raw_parts_mut(strings, size)
        };
        for byte in storage.iter_mut() {
            if matches!(*byte, b'\t' | b'\n') {
                *byte = 0;
            }
        }
        ffi_output::bytes(storage);
        Some(Self { input, strings })
    }

    fn string(&self, field: &[u8]) -> *mut c_char {
        // SAFETY: Every field is a subslice of input. The copy has a NUL at
        // the end of each field, including fields at the end of the input.
        unsafe {
            let offset = field.as_ptr().offset_from(self.input.as_ptr());
            self.strings.offset(offset).cast()
        }
    }

    fn number(&self, field: &[u8]) -> u32 {
        // SAFETY: The field is stored as a NUL-terminated string. Use the
        // host conversion to preserve the C reader's sign and overflow rules.
        unsafe { libc::strtoul(self.string(field), ptr::null_mut(), 10) as u32 }
    }

    fn parameters(
        &self,
        list: &[u8],
        owner: c_int,
        rows: &mut Rows<TypeParameter>,
    ) {
        for (position, name) in list.split(|&b| b == b',').enumerate() {
            if name.is_empty() {
                break;
            }
            let start = self.string(name);
            // SAFETY: The next byte is a comma in the list or the field NUL.
            unsafe { start.add(name.len()).write(0) };
            rows.push(TypeParameter {
                owner,
                position: position as c_int,
                name: start,
            });
        }
    }
}

fn fields<const N: usize>(line: &[u8]) -> Option<[&[u8]; N]> {
    let mut parts = line.split(|&b| b == b'\t').skip(1);
    let mut out: [&[u8]; N] = [&[]; N];
    for field in &mut out {
        *field = parts.next()?;
    }
    parts.next().is_none().then_some(out)
}

fn index(field: &[u8], limit: usize) -> Option<usize> {
    if field.is_empty()
        || field.len() > 8
        || !field.iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let value = field.iter().fold(0, |n, &b| n * 10 + usize::from(b - b'0'));
    (value < limit).then_some(value)
}

fn list_count(field: &[u8], separator: u8) -> c_int {
    if field.is_empty() {
        return 0;
    }
    1 + field.iter().filter(|&&b| b == separator).count() as c_int
}

fn lines(input: &[u8]) -> impl Iterator<Item = &[u8]> + Clone {
    input
        .strip_suffix(b"\n")
        .unwrap_or(input)
        .split(|&b| b == b'\n')
}

fn read_scope(reader: &Reader, blob: &CStr) -> Option<Tables> {
    let text = ScopeText::new(reader, blob)?;
    let mut records = lines(text.input);
    if records.next()? != b"cs1" {
        return None;
    }

    let (mut nr, mut nu, mut nt, mut nm, mut ns, mut np) = (1, 0, 0, 0, 0, 0);
    for line in records.clone() {
        match line.first()? {
            b'R' => nr += 1,
            b'U' => nu += 1,
            b'T' => nt += 1,
            b'M' => nm += 1,
            b'X' => ns += 1,
            _ => {}
        }
        if matches!(line.first(), Some(b'T' | b'M')) {
            np += list_count(line, b',') as usize;
        }
    }

    let mut regions = Rows::new(reader, nr)?;
    let mut usings = Rows::new(reader, nu)?;
    let mut types = Rows::<Type>::new(reader, nt)?;
    let mut members = Rows::new(reader, nm)?;
    let mut spans = Rows::new(reader, ns)?;
    let mut parameters = Rows::new(reader, np)?;
    regions.push(Region {
        parent: NONE,
        ..Region::default()
    });

    for line in records {
        match line.first()? {
            b'R' => {
                let [id, parent, start, end, path] = fields(line)?;
                let id = index(id, nr)?;
                let parent = index(parent, id)?;
                if id != regions.len || path.is_empty() {
                    return None;
                }
                let parent_namespace = regions.as_slice()[parent].namespace;
                // SAFETY: The parent exists in the C namespace table. The
                // callback borrows the NUL-terminated path for this call.
                let namespace = unsafe {
                    (reader.declare_namespace)(
                        reader.work,
                        parent_namespace,
                        text.string(path),
                    )
                };
                if namespace < 0 {
                    return None;
                }
                regions.push(Region {
                    parent: parent as c_int,
                    namespace,
                    start: text.number(start),
                    end: text.number(end),
                    ..Region::default()
                });
            }
            b'U' => {
                let [region, kind, alias, target] = fields(line)?;
                let region = index(region, regions.len)? as c_int;
                let (&kind, flags) = kind.split_first()?;
                if !b"nsa".contains(&kind) || !matches!(flags, b"" | b"g") {
                    return None;
                }
                usings.push(Using {
                    region,
                    kind,
                    global: flags == b"g",
                    alias: if alias == b"-" {
                        ffi_output::c_str(c"")
                    } else {
                        text.string(alias)
                    },
                    target: text.string(target),
                    namespace: NONE,
                    entity: NONE,
                    ..Using::default()
                });
            }
            b'T' => {
                let [region, start, end, kind, outer, name, params, bases] =
                    fields(line)?;
                let region = index(region, regions.len)? as c_int;
                let (&kind, flags) = kind.split_first()?;
                let partial = flags.starts_with(b"p");
                let flags = flags.strip_prefix(b"p").unwrap_or(flags);
                if !b"csiertd".contains(&kind) || !matches!(flags, b"" | b"!") {
                    return None;
                }
                let (outer, depth) = if outer == b"-" {
                    (NONE, 0)
                } else {
                    let outer = index(outer, types.len)?;
                    (outer as c_int, types.as_slice()[outer].depth + 1)
                };
                if name.is_empty()
                    || name.len() >= NAME_CAPACITY
                    || depth >= MAX_NEST
                {
                    return None;
                }
                text.parameters(params, types.len as c_int, &mut parameters);
                types.push(Type {
                    region,
                    start: text.number(start),
                    end: text.number(end),
                    kind,
                    partial,
                    incomplete: flags == b"!",
                    outer,
                    depth,
                    name: text.string(name),
                    bases: text.string(bases),
                    arity: list_count(params, b','),
                    entity: NONE,
                    ..Type::default()
                });
            }
            b'M' => {
                let [start, kind, explicit, owner, name, params, signature] =
                    fields(line)?;
                let owner = index(owner, types.len)? as c_int;
                let (&kind, flags) = kind.split_first()?;
                if !b"cvpeox".contains(&kind)
                    || !matches!(flags, b"" | b"s")
                    || name.is_empty()
                    || name.len() >= NAME_CAPACITY
                {
                    return None;
                }
                let callable = b"cox".contains(&kind);
                text.parameters(
                    params,
                    (types.capacity + members.len) as c_int,
                    &mut parameters,
                );
                members.push(Member {
                    start: text.number(start),
                    owner,
                    arity: list_count(params, b','),
                    kind,
                    explicit: explicit.starts_with(b"1"),
                    is_static: flags == b"s",
                    name: text.string(name),
                    signature: if callable {
                        text.string(signature)
                    } else {
                        ptr::null()
                    },
                    params: if callable {
                        list_count(signature, b'|')
                    } else {
                        0
                    },
                    ..Member::default()
                });
            }
            b'X' => {
                let [from, to] = fields(line)?;
                spans.push(Span {
                    from: text.number(from),
                    to: text.number(to),
                });
            }
            b'Q' => {
                let [name] = fields(line)?;
                // SAFETY: The callback borrows the NUL-terminated name, which
                // the C index copies if it needs to record it.
                if name.is_empty()
                    || !unsafe {
                        (reader.quarantine)(reader.work, text.string(name))
                    }
                {
                    return None;
                }
            }
            _ => return None,
        }
    }

    let directives = usings.as_slice();
    directives.sort_unstable_by_key(|u| (u.region, u.target.addr()));
    let mut next = 0;
    for (id, region) in regions.as_slice().iter_mut().enumerate() {
        region.using_start = next as c_int;
        while next < directives.len() && directives[next].region as usize == id {
            next += 1;
        }
        region.using_end = next as c_int;
    }

    let ranges = spans.as_slice();
    ranges.sort_unstable_by_key(|span| (span.from, span.to));
    if !ranges.is_empty() {
        let mut last = 0;
        for i in 1..ranges.len() {
            if ranges[i].from <= ranges[last].to {
                ranges[last].to = ranges[last].to.max(ranges[i].to);
            } else {
                last += 1;
                ranges[last] = ranges[i];
            }
        }
        spans.len = last + 1;
    }

    parameters.as_slice().sort_unstable_by_key(|p| {
        // SAFETY: Parameter names point into the arena and end at a NUL.
        (
            p.owner,
            unsafe { CStr::from_ptr(p.name) }.to_bytes(),
            p.position,
        )
    });
    let mut members_by_start = Rows::new(reader, members.len)?;
    for i in 0..members.len {
        members_by_start.push(i as c_int);
    }
    let member_rows = members.as_slice();
    members_by_start.as_slice().sort_unstable_by_key(|&i| {
        let m = &member_rows[i as usize];
        (m.start, !(m.kind == b'c' && m.arity > 0), i)
    });

    Some(Tables {
        regions: regions.publish(),
        region_count: regions.len as c_int,
        usings: usings.publish(),
        using_count: usings.len as c_int,
        types: types.publish(),
        type_count: types.len as c_int,
        members: members.publish(),
        member_count: members.len as c_int,
        unplaced: spans.publish(),
        unplaced_count: spans.len as c_int,
        type_parameters: parameters.publish(),
        type_parameter_count: parameters.len as c_int,
        members_by_start: if members.len == 0 {
            ptr::null_mut()
        } else {
            members_by_start.publish()
        },
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_read_scope(
    blob: *const c_char,
    reader: *const Reader,
    out: *mut Tables,
) -> bool {
    // SAFETY: C supplies a live reader, a NUL-terminated scope and writable
    // output. The reader's allocations live until the index is destroyed.
    let (reader, blob) = unsafe { (&*reader, CStr::from_ptr(blob)) };
    let Some(tables) = read_scope(reader, blob) else {
        return false;
    };
    unsafe { ffi_output::write(out, tables) };
    true
}
