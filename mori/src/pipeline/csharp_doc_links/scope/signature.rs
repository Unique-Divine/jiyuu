//! Match a written C# parameter list to a member signature.

use super::super::{Reference, Segment, close, open, trim};
use super::{Member, Tables, Type, TypeParameter};
use std::ffi::{CStr, c_char, c_int};
use std::slice;

const NO_FIT: c_int = 0;
const UNKNOWN_FIT: c_int = 1;
const EXACT_FIT: c_int = 2;

fn suffix_start(name: &[u8]) -> usize {
    name.iter()
        .rposition(|byte| !b"[],*".contains(byte))
        .map_or(0, |index| index + 1)
}

fn slot(name: &[u8]) -> Option<(bool, c_int)> {
    let ticks = name.iter().take_while(|&&byte| byte == b'`').count();
    if !matches!(ticks, 1 | 2) || ticks == name.len() {
        return None;
    }
    let mut position = 0;
    for &byte in &name[ticks..] {
        if !byte.is_ascii_digit() || position > 4096 {
            return None;
        }
        position = position * 10 + c_int::from(byte - b'0');
    }
    Some((ticks == 2, position))
}

fn argument_at(segment: &Segment, name: &[u8]) -> Option<c_int> {
    if segment.args.is_null() {
        return None;
    }
    // SAFETY: The parsed segment borrows its argument span from the cref.
    let args = unsafe { slice::from_raw_parts(segment.args, segment.args_len) };
    let mut depth = 0;
    let mut start = 0;
    let mut position = 0;
    for (index, byte) in args.iter().chain(b",").copied().enumerate() {
        if open(byte) {
            depth += 1;
        } else if close(byte) {
            depth -= 1;
        } else if byte == b',' && depth == 0 {
            if trim(&args[start..index]) == name {
                return Some(position);
            }
            position += 1;
            start = index + 1;
        }
    }
    None
}

struct Signature<'a> {
    reference: &'a Reference,
    types: &'a [Type],
    parameters: &'a [TypeParameter],
    member: &'a Member,
    member_index: c_int,
    type_segment: c_int,
    member_segment: c_int,
}

fn parameter_position(
    parameters: &[TypeParameter],
    owner: c_int,
    name: &[u8],
) -> Option<c_int> {
    // Use the native reader's midpoint rule because a damaged record can
    // repeat a parameter name at two positions.
    let (mut lo, mut hi) = (0, parameters.len());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let parameter = &parameters[mid];
        let order = parameter.owner.cmp(&owner).then_with(|| {
            // SAFETY: The arena stores each parameter as a NUL-terminated name.
            let declared = unsafe { CStr::from_ptr(parameter.name) }.to_bytes();
            declared.cmp(name)
        });
        match order {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => return Some(parameter.position),
        }
    }
    None
}

impl Signature<'_> {
    fn written_argument(&self, segment: c_int, written: &[u8]) -> Option<c_int> {
        let index = usize::try_from(segment).ok()?;
        argument_at(self.reference.segments.get(index)?, written)
    }

    fn same_variable(&self, written: &[u8], declared: &[u8]) -> bool {
        let written_slot = slot(written);
        if let Some(position) = parameter_position(
            self.parameters,
            self.types.len() as c_int + self.member_index,
            declared,
        ) {
            return match written_slot {
                Some((method, slot)) => method && slot == position,
                None => {
                    self.written_argument(self.member_segment, written)
                        == Some(position)
                }
            };
        }

        let mut local = self.member.owner;
        let mut segment = self.type_segment;
        while local >= 0 {
            let declaration = &self.types[local as usize];
            if let Some(position) =
                parameter_position(self.parameters, local, declared)
            {
                return match written_slot {
                    Some((method, slot)) => {
                        let mut before = 0;
                        let mut outer = declaration.outer;
                        while outer >= 0 {
                            let outer_type = &self.types[outer as usize];
                            before += outer_type.arity;
                            outer = outer_type.outer;
                        }
                        !method && slot == before + position
                    }
                    None => {
                        self.written_argument(segment, written) == Some(position)
                    }
                };
            }
            local = declaration.outer;
            segment -= 1;
        }
        false
    }

    fn fit(&self) -> c_int {
        if self.member.params == 0 {
            return EXACT_FIT;
        }
        // SAFETY: A callable member with parameters has a NUL-terminated signature.
        let declared =
            unsafe { CStr::from_ptr(self.member.signature) }.to_bytes();
        let written = &self.reference.params[..self.member.params as usize];
        let mut fit = EXACT_FIT;
        for (written, declared) in
            written.iter().zip(declared.split(|&byte| byte == b'|'))
        {
            let written = CStr::from_bytes_until_nul(written)
                .expect("a parsed parameter is NUL-terminated")
                .to_bytes();
            if written == declared {
                continue;
            }
            let (written_type, written_suffix) =
                written.split_at(suffix_start(written));
            let (declared_type, declared_suffix) =
                declared.split_at(suffix_start(declared));
            if written_suffix == declared_suffix
                && self.same_variable(written_type, declared_type)
            {
                continue;
            }
            if written != b"?" && declared != b"?" {
                return NO_FIT;
            }
            fit = UNKNOWN_FIT;
        }
        fit
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_parameter_position(
    parameters: *const TypeParameter,
    count: c_int,
    owner: c_int,
    name: *const c_char,
    length: usize,
) -> c_int {
    if count == 0 {
        return -1;
    }
    // SAFETY: The index supplies its initialized parameter rows and a lookup
    // name containing length readable bytes.
    let parameters =
        unsafe { slice::from_raw_parts(parameters, count as usize) };
    let name = unsafe { slice::from_raw_parts(name.cast(), length) };
    parameter_position(parameters, owner, name).unwrap_or(-1)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_signature_fit(
    tables: *const Tables,
    reference: *const Reference,
    type_segment: c_int,
    member_segment: c_int,
    member_index: c_int,
    work: Option<unsafe extern "C" fn(u64)>,
) -> c_int {
    // SAFETY: The resolver provides initialized declaration tables and a valid
    // member index. The parsed reference and graph index live through lookup.
    let (tables, reference) = unsafe { (&*tables, &*reference) };
    let member = unsafe { &*tables.members.add(member_index as usize) };
    if member.params != reference.param_count {
        return NO_FIT;
    }
    if let Some(work) = work {
        // SAFETY: The native work callback only updates its test counter.
        unsafe { work(member.params as u64) };
    }
    let types = unsafe {
        slice::from_raw_parts(tables.types, tables.type_count as usize)
    };
    let parameters = if tables.type_parameter_count == 0 {
        &[]
    } else {
        unsafe {
            slice::from_raw_parts(
                tables.type_parameters,
                tables.type_parameter_count as usize,
            )
        }
    };
    Signature {
        reference,
        types,
        parameters,
        member,
        member_index,
        type_segment,
        member_segment,
    }
    .fit()
}
