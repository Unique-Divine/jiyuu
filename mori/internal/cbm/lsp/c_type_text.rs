//! Parse the type text carried by C and C++ definitions into native arena types.

use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr::null;

use crate::c_builtin_names::is_builtin_type;
use crate::ffi_output::{c_str, written};
use crate::go_eval::native::{
    Type, cbm_type_builtin, cbm_type_func, cbm_type_named, cbm_type_pointer,
    cbm_type_slice, cbm_type_unknown,
};
use crate::rust_rustdoc::cbm_type_reference;
use crate::ts_type_text::ffi::{cbm_type_template, cbm_type_type_param};

unsafe extern "C" {
    fn cbm_type_rvalue_ref(arena: *mut c_void, element: Type) -> Type;
}

const PREFIX_QUALIFIERS: &[&[u8]] =
    &[b"const ", b"volatile ", b"struct ", b"union ", b"enum "];
const TRAILING_QUALIFIERS: &[&[u8]] =
    &[b"const", b"volatile", b"restrict", b"__restrict"];
const MAX_TEMPLATE_ARGS: usize = 16;

fn trim_end(text: &[u8]) -> &[u8] {
    let end = text
        .iter()
        .rposition(|&byte| byte != b' ')
        .map_or(0, |index| index + 1);
    &text[..end]
}

fn namespace_separator(text: &[u8]) -> Option<usize> {
    text.windows(2).position(|pair| pair == b"::")
}

fn qualified_name(name: &[u8], module: &[u8]) -> CString {
    let bytes = if let Some(mut separator) = namespace_separator(name) {
        let mut bytes = Vec::with_capacity(name.len());
        let mut rest = name;
        loop {
            bytes.extend_from_slice(&rest[..separator]);
            bytes.push(b'.');
            rest = &rest[separator + 2..];
            let Some(next) = namespace_separator(rest) else {
                bytes.extend_from_slice(rest);
                break;
            };
            separator = next;
        }
        bytes
    } else if module.is_empty() {
        name.to_vec()
    } else {
        [module, b".", name].concat()
    };
    CString::new(bytes).expect("type names come from C strings")
}

/// The caller lends the arena for all recursive calls. All names come from C strings.
unsafe fn template(
    arena: *mut c_void,
    name: &[u8],
    arguments: &[u8],
    module: &[u8],
) -> Type {
    let name = trim_end(name);
    let name_module = if name.contains(&b'.') { b"" } else { module };
    let name = qualified_name(name, name_module);
    let mut types = [null(); MAX_TEMPLATE_ARGS];
    let mut count = 0;
    let mut depth = 0isize;
    let mut start = 0;
    // SAFETY: The live arena owns every parsed argument. C copies the name
    // and the indicated initialized entries before returning.
    unsafe {
        for (end, byte) in arguments.iter().copied().chain([0]).enumerate() {
            match byte {
                b'<' => {
                    depth += 1;
                    continue;
                }
                b'>' => {
                    depth -= 1;
                    continue;
                }
                b',' if depth == 0 => {}
                0 => {}
                _ => continue,
            }
            let argument = trim_end(&arguments[start..end]);
            if let Some(first) = argument.iter().position(|&byte| byte != b' ') {
                types[count] = parse(arena, &argument[first..], module);
                count += 1;
                if count == types.len() {
                    break;
                }
            }
            start = end + 1;
        }
        written(types.as_ptr(), count);
        cbm_type_template(arena, c_str(&name), types.as_ptr(), count as i32)
    }
}

/// The caller lends the arena for all recursive calls. Both inputs are NUL-free.
unsafe fn parse(arena: *mut c_void, mut text: &[u8], module: &[u8]) -> Type {
    // SAFETY: The arena outlives all constructors. The constructors copy
    // temporary names and arrays and retain only arena type pointers.
    unsafe {
        if text.is_empty() {
            return cbm_type_unknown();
        }
        while let Some(rest) = PREFIX_QUALIFIERS
            .iter()
            .find_map(|&qualifier| text.strip_prefix(qualifier))
        {
            text = rest;
        }

        if text.ends_with(b")")
            && !text.starts_with(b"decltype(")
            && let Some(open) = text.windows(2).position(|pair| pair == b"(*")
            && open > 0
        {
            let returns =
                [parse(arena, trim_end(&text[..open]), module), null()];
            written(returns.as_ptr(), returns.len());
            return cbm_type_func(arena, null(), null(), returns.as_ptr());
        }

        for &qualifier in TRAILING_QUALIFIERS {
            if let Some(inner) = text.strip_suffix(qualifier)
                && matches!(inner.last(), Some(b'*' | b' '))
            {
                return parse(arena, trim_end(inner), module);
            }
        }

        if text.ends_with(b"]")
            && let Some(open) = text.iter().rposition(|&byte| byte == b'[')
            && open > 0
        {
            return cbm_type_slice(
                arena,
                parse(arena, trim_end(&text[..open]), module),
            );
        }

        if let Some(inner) = text.strip_suffix(b"*") {
            return cbm_type_pointer(
                arena,
                parse(arena, trim_end(inner), module),
            );
        }

        if let Some(inner) = text.strip_suffix(b"&") {
            let inner = trim_end(inner);
            if let Some(inner) = inner.strip_suffix(b"&") {
                return cbm_type_rvalue_ref(
                    arena,
                    parse(arena, trim_end(inner), module),
                );
            }
            return cbm_type_reference(arena, parse(arena, inner, module));
        }

        if let Some(inner) = text
            .strip_prefix(b"decltype(")
            .and_then(|inner| inner.strip_suffix(b")"))
            && !inner.is_empty()
        {
            if inner == b"auto" {
                return cbm_type_unknown();
            }
            return parse(
                arena,
                inner.strip_suffix(b"()").unwrap_or(inner),
                module,
            );
        }

        if is_builtin_type(text) {
            let name = CString::new(text).expect("builtin name is NUL-free");
            return cbm_type_builtin(arena, c_str(&name));
        }

        if matches!(
            text,
            [b'T' | b'U' | b'V' | b'K' | b'W'] | [b'T', b'1'..=b'9']
        ) {
            let name =
                CString::new(text).expect("type parameter name is NUL-free");
            return cbm_type_type_param(arena, c_str(&name));
        }

        if let Some(body) = text.strip_suffix(b">")
            && let Some(open) = body.iter().position(|&byte| byte == b'<')
        {
            return template(arena, &body[..open], &body[open + 1..], module);
        }

        let name = qualified_name(text, module);
        cbm_type_named(arena, c_str(&name))
    }
}

/// Non-null text and module pointers lend C strings. The result is owned by the arena.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_parse_return_type_text(
    arena: *mut c_void,
    text: *const c_char,
    module: *const c_char,
) -> Type {
    // SAFETY: C lends the arena and live strings for this call.
    unsafe {
        if text.is_null() {
            return cbm_type_unknown();
        }
        let text = CStr::from_ptr(text).to_bytes();
        let module = if module.is_null() {
            b""
        } else {
            CStr::from_ptr(module).to_bytes()
        };
        parse(arena, text, module)
    }
}
