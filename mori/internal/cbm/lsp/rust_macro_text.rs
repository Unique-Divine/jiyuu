//! Match and substitute the macro metavars used by Rust call resolution.

use std::ffi::{CStr, c_char, c_int};
use std::{ptr, slice};

use crate::ffi_output;
use crate::native_type_registry::{Arena, cbm_arena_alloc};

const MAX_BINDINGS: usize = 32;
const MAX_NAME_BYTES: usize = 32;

#[repr(C)]
#[derive(Clone, Copy)]
struct Binding {
    name: [u8; MAX_NAME_BYTES],
    value: *const u8,
    value_len: c_int,
}

// The C expander clears this environment before matching a rule.
#[repr(C)]
pub(super) struct Bindings {
    entries: [Binding; MAX_BINDINGS],
    count: c_int,
}

impl Bindings {
    pub(super) fn empty() -> Self {
        const EMPTY: Binding = Binding {
            name: [0; MAX_NAME_BYTES],
            value: ptr::null(),
            value_len: 0,
        };
        Self {
            entries: [EMPTY; MAX_BINDINGS],
            count: 0,
        }
    }

    fn bind(&mut self, name: &[u8], value: &[u8]) -> bool {
        if name.is_empty() || name.len() >= MAX_NAME_BYTES {
            return false;
        }
        let next = self.count + 1;
        let Some(entry) = self.entries.get_mut(self.count as usize) else {
            return false;
        };
        entry.name[..name.len()].copy_from_slice(name);
        entry.name[name.len()] = 0;
        // SAFETY: C lent an initialized environment. Each write targets a live field.
        unsafe {
            ffi_output::written(entry.name.as_ptr(), name.len() + 1);
            ffi_output::write(&mut entry.value, value.as_ptr());
            ffi_output::write(&mut entry.value_len, value.len() as c_int);
            ffi_output::write(&mut self.count, next);
        }
        true
    }

    /// # Safety
    /// The captured invocation text stays live for this lookup.
    unsafe fn get(&self, name: &[u8]) -> Option<&[u8]> {
        let binding =
            self.entries[..self.count as usize].iter().find(|binding| {
                binding.name.starts_with(name)
                    && binding.name.get(name.len()) == Some(&0)
            })?;
        // SAFETY: A non-null binding records a span of the live invocation text.
        (!binding.value.is_null()).then(|| unsafe {
            slice::from_raw_parts(binding.value, binding.value_len as usize)
        })
    }
}

fn whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

fn skip_trivia(text: &[u8], mut at: usize) -> usize {
    while let Some(&byte) = text.get(at) {
        if whitespace(byte) {
            at += 1;
        } else if text[at..].starts_with(b"//") {
            at += 2;
            while at < text.len() && text[at] != b'\n' {
                at += 1;
            }
        } else {
            break;
        }
    }
    at
}

fn identifier(text: &[u8], from: usize) -> usize {
    if !text
        .get(from)
        .is_some_and(|byte| *byte == b'_' || byte.is_ascii_alphabetic())
    {
        return from;
    }
    let end = text[from + 1..]
        .iter()
        .take_while(|&&byte| byte == b'_' || byte.is_ascii_alphanumeric())
        .count();
    from + 1 + end
}

fn character(text: &[u8], from: usize) -> usize {
    let end = from
        + if text.get(from + 1) == Some(&b'\\') {
            3
        } else {
            2
        };
    if text.get(end) == Some(&b'\'') {
        end + 1
    } else {
        from
    }
}

fn balanced(text: &[u8], from: usize) -> usize {
    if !matches!(text.get(from), Some(b'(' | b'[' | b'{')) {
        return from;
    }
    let mut depth = 1_usize;
    let mut at = from + 1;
    while at < text.len() && depth != 0 {
        match text[at] {
            b'"' => {
                at += 1;
                while at < text.len() && text[at] != b'"' {
                    at += if text[at] == b'\\' && at + 1 < text.len() {
                        2
                    } else {
                        1
                    };
                }
                at += usize::from(at < text.len());
            }
            b'\'' => {
                let end = character(text, at);
                at = if end == at {
                    identifier(text, at + 1)
                } else {
                    end
                };
            }
            b'(' | b'[' | b'{' => {
                depth += 1;
                at += 1;
            }
            b')' | b']' | b'}' => {
                depth -= 1;
                at += 1;
            }
            _ => at += 1,
        }
    }
    at
}

fn literal(text: &[u8], from: usize) -> usize {
    match text[from] {
        b'"' => balanced(text, from),
        b'\'' => character(text, from),
        b'-' | b'0'..=b'9' => {
            let mut at = from + usize::from(text[from] == b'-');
            while at < text.len()
                && (text[at].is_ascii_hexdigit()
                    || matches!(text[at], b'_' | b'.' | b'x' | b'X' | b'o'))
            {
                at += 1;
            }
            identifier(text, at)
        }
        _ => identifier(text, from),
    }
}

fn fragment(text: &[u8], from: usize, kind: &[u8]) -> usize {
    let from = skip_trivia(text, from);
    let Some(&byte) = text.get(from) else {
        return from;
    };
    match kind {
        b"ident" => identifier(text, from),
        b"literal" => literal(text, from),
        b"tt" => match byte {
            b'(' | b'[' | b'{' => balanced(text, from),
            b'"' | b'\'' => literal(text, from),
            b'_' | b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' => {
                let end = identifier(text, from);
                if end == from {
                    literal(text, from)
                } else {
                    end
                }
            }
            _ => from + 1,
        },
        b"block" if byte == b'{' => balanced(text, from),
        b"block" => from,
        _ => {
            let mut at = from;
            while at < text.len() {
                match text[at] {
                    b'"' | b'\'' => at = literal(text, at).max(at + 1),
                    b'(' | b'[' | b'{' => at = balanced(text, at),
                    b')' | b']' | b'}' | b',' => break,
                    b';' if kind == b"stmt" => break,
                    _ => at += 1,
                }
            }
            at
        }
    }
}

fn match_pattern(pattern: &[u8], input: &[u8], bindings: &mut Bindings) -> bool {
    let mut pat = 0;
    let mut arg = 0;
    while pat < pattern.len() {
        pat = skip_trivia(pattern, pat);
        arg = skip_trivia(input, arg);
        let Some(&byte) = pattern.get(pat) else { break };
        if byte != b'$' {
            if input.get(arg) != Some(&byte) {
                return false;
            }
            pat += 1;
            arg += 1;
            continue;
        }
        pat = skip_trivia(pattern, pat + 1);
        if pattern.get(pat) == Some(&b'(') {
            // The matcher accepts a repetition as a wildcard up to the next literal byte.
            pat = balanced(pattern, pat);
            if pattern
                .get(pat)
                .is_some_and(|&byte| !matches!(byte, b' ' | b'$' | b'\n'))
            {
                pat += 1;
            }
            if matches!(pattern.get(pat), Some(b'*' | b'+' | b'?')) {
                pat += 1;
            }
            let next = pattern[pat..]
                .iter()
                .copied()
                .find(|&byte| !whitespace(byte));
            arg = next
                .and_then(|target| {
                    input[arg..].iter().position(|&byte| byte == target)
                })
                .map_or(input.len(), |position| arg + position);
            continue;
        }
        let name_start = pat;
        pat = identifier(pattern, pat);
        if pat == name_start {
            return false;
        }
        let name = &pattern[name_start..pat];
        let mut kind: &[u8] = b"tt";
        if pattern.get(pat) == Some(&b':') {
            let start = pat + 1;
            pat = identifier(pattern, start);
            if (1..16).contains(&(pat - start)) {
                kind = &pattern[start..pat];
            }
        }
        let end = fragment(input, arg, kind);
        if end <= arg || !bindings.bind(name, &input[arg..end]) {
            return false;
        }
        arg = end;
    }
    skip_trivia(input, arg) == input.len()
}

/// # Safety
/// The arena and captured text stay live. The output is a fresh arena string.
unsafe fn substitute(
    arena: *mut Arena,
    text: &[u8],
    bindings: &Bindings,
) -> *mut c_char {
    let Some(capacity) = text
        .len()
        .checked_mul(4)
        .and_then(|len| len.checked_add(4097))
    else {
        return ptr::null_mut();
    };
    let cap = capacity - 1;
    // SAFETY: The caller lends the arena and the output never aliases text or a binding.
    unsafe {
        let out = cbm_arena_alloc(arena, capacity).cast::<u8>();
        if out.is_null() {
            return ptr::null_mut();
        }
        let mut pos = 0;
        let mut len = 0;
        while pos < text.len() {
            if text[pos] == b'$' && pos + 1 < text.len() {
                if text[pos + 1] == b'(' {
                    let start = pos + 2;
                    let after = balanced(text, pos + 1);
                    let end = (after - 1).max(start);
                    let inner = substitute(arena, &text[start..end], bindings);
                    if !inner.is_null() {
                        let body = CStr::from_ptr(inner).to_bytes();
                        if len + body.len() < cap {
                            ptr::copy_nonoverlapping(
                                body.as_ptr(),
                                out.add(len),
                                body.len(),
                            );
                            len += body.len();
                        }
                    }
                    pos = after;
                    if text
                        .get(pos)
                        .is_some_and(|&byte| !matches!(byte, b' ' | b'\n'))
                    {
                        pos += 1;
                    }
                    if matches!(text.get(pos), Some(b'*' | b'+' | b'?')) {
                        pos += 1;
                    }
                    continue;
                }
                let start = pos + 1;
                let end = identifier(text, start);
                if (1..MAX_NAME_BYTES).contains(&(end - start))
                    && let Some(value) = bindings.get(&text[start..end])
                    && len + value.len() < cap
                {
                    ptr::copy_nonoverlapping(
                        value.as_ptr(),
                        out.add(len),
                        value.len(),
                    );
                    len += value.len();
                    pos = end;
                    continue;
                }
            }
            if len < cap {
                out.add(len).write(text[pos]);
                len += 1;
            }
            pos += 1;
        }
        out.add(len).write(0);
        ffi_output::written(out, len + 1);
        out.cast()
    }
}

/// # Safety
/// The strings cover their lengths and outlive the captured bindings. The
/// caller lends initialized, exclusive binding storage.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_macro_match(
    pattern: *const u8,
    pattern_len: c_int,
    input: *const u8,
    input_len: c_int,
    bindings: &mut Bindings,
) -> bool {
    // SAFETY: The caller supplies the borrowed input ranges.
    unsafe {
        match_pattern(
            slice::from_raw_parts(pattern, pattern_len as usize),
            slice::from_raw_parts(input, input_len as usize),
            bindings,
        )
    }
}

/// # Safety
/// The caller lends live bindings, transcriber text, and an arena for the output.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_macro_substitute(
    arena: *mut Arena,
    text: *const u8,
    len: c_int,
    bindings: &Bindings,
) -> *mut c_char {
    // SAFETY: The caller supplies the input range, captured text, and output arena.
    unsafe {
        substitute(arena, slice::from_raw_parts(text, len as usize), bindings)
    }
}
