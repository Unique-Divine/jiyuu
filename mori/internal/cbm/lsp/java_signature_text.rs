//! Materialize Java signature type spellings in the native registry's arena.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::null;

use crate::go_eval::native::{
    Type, cbm_type_builtin, cbm_type_named, cbm_type_slice, cbm_type_unknown,
};
use crate::java_type_node::{cbm_java_named_type_name, cbm_type_template};
use crate::native_type_registry::{TypeRegistry, cbm_registry_lookup_type};

const MAX_ARGUMENTS: usize = 16;

#[repr(C)]
struct SignatureNames {
    primitives: *const *const c_char,
    java_lang: *const *const c_char,
    fallback_packages: *const *const c_char,
}

unsafe extern "C" {
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
}

struct Parser<'a> {
    arena: *mut c_void,
    registry: *const TypeRegistry,
    names: &'a SignatureNames,
    parent_class: Option<&'a [u8]>,
    module: Option<&'a [u8]>,
}

fn c_name(bytes: Vec<u8>) -> CString {
    let name = CString::new(bytes).expect("signature bytes come from C strings");
    // SAFETY: The whole C string, including the terminator, is initialized.
    unsafe {
        cbm_ffi_mark_written(name.as_ptr().cast(), name.count_bytes() + 1)
    };
    name
}

fn qualified(prefix: &[u8], name: &[u8]) -> CString {
    c_name([prefix, b".", name].concat())
}

unsafe fn names<'a>(
    mut table: *const *const c_char,
) -> impl Iterator<Item = &'a [u8]> {
    std::iter::from_fn(move || {
        // SAFETY: The caller lends a null-terminated table of C strings.
        unsafe {
            let item = *table;
            if item.is_null() {
                return None;
            }
            table = table.add(1);
            Some(CStr::from_ptr(item).to_bytes())
        }
    })
}

fn split_type(text: &[u8]) -> (&[u8], &[u8]) {
    let Some(open) = text.iter().position(|&byte| byte == b'<') else {
        return (text, b"");
    };
    let rest = &text[open + 1..];
    let mut depth = 1;
    for (index, byte) in rest.iter().enumerate() {
        match byte {
            b'<' => depth += 1,
            b'>' => {
                depth -= 1;
                if depth == 0 {
                    return (&text[..open], &rest[..index]);
                }
            }
            _ => {}
        }
    }
    (&text[..open], b"")
}

fn arguments(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut depth = 0;
    text.split(move |&byte| {
        match byte {
            b'<' => depth += 1,
            b'>' => depth -= 1,
            _ => {}
        }
        byte == b',' && depth == 0
    })
    .filter_map(|argument| {
        let start = argument
            .iter()
            .position(|&byte| byte != b' ' && byte != b'\t')?;
        let end = argument
            .iter()
            .rposition(|&byte| byte != b' ' && byte != b'\t')?;
        Some(&argument[start..=end])
    })
    .take(MAX_ARGUMENTS)
}

impl Parser<'_> {
    fn registered(&self, name: &CStr) -> bool {
        // SAFETY: The native registry and the candidate C string are live.
        unsafe {
            !cbm_registry_lookup_type(self.registry, name.as_ptr()).is_null()
        }
    }

    fn named(&self, name: &CStr) -> Type {
        // SAFETY: The arena is live and the constructor copies the C string.
        unsafe { cbm_type_named(self.arena, name.as_ptr()) }
    }

    fn base(&self, name: &[u8]) -> Type {
        // SAFETY: C lends all three name tables throughout the parse. Native
        // type constructors copy temporary strings into the live arena.
        unsafe {
            if names(self.names.primitives).any(|primitive| primitive == name) {
                return cbm_type_builtin(
                    self.arena,
                    c_name(name.to_vec()).as_ptr(),
                );
            }
            if name.contains(&b'.') {
                return self.named(&c_name(name.to_vec()));
            }
            if names(self.names.java_lang).any(|class| class == name) {
                return self.named(&qualified(b"java.lang", name));
            }
            if !self.registry.is_null() {
                let mut parent = self.parent_class;
                while let Some(class) = parent {
                    let candidate = qualified(class, name);
                    if self.registered(&candidate) {
                        return self.named(&candidate);
                    }
                    parent = class
                        .iter()
                        .rposition(|&byte| byte == b'.')
                        .map(|dot| &class[..dot]);
                }
                for package in names(self.names.fallback_packages) {
                    let candidate = qualified(package, name);
                    if self.registered(&candidate) {
                        return self.named(&candidate);
                    }
                }
            }
            if let Some(module) = self.module.filter(|module| !module.is_empty())
            {
                return self.named(&qualified(module, name));
            }
            self.named(&c_name(name.to_vec()))
        }
    }

    fn parse(&self, mut text: &[u8]) -> Type {
        let mut dimensions = 0;
        while let Some(element) = text.strip_suffix(b"[]") {
            text = element;
            dimensions += 1;
        }
        let (name, argument_text) = split_type(text);
        let mut result = self.base(name);
        // SAFETY: The base and children are native types. The template
        // constructor copies the argument array and its name before returning.
        unsafe {
            if !argument_text.is_empty() {
                let name = cbm_java_named_type_name(result);
                if !name.is_null() {
                    let mut args = [null(); MAX_ARGUMENTS];
                    let mut count = 0;
                    for argument in arguments(argument_text) {
                        args[count] = self.parse(argument);
                        count += 1;
                    }
                    if count > 0 {
                        cbm_ffi_mark_written(
                            args.as_ptr().cast(),
                            size_of_val(&args[..count]),
                        );
                        result = cbm_type_template(
                            self.arena,
                            name,
                            args.as_ptr(),
                            count as c_int,
                        );
                    }
                }
            }
            for _ in 0..dimensions {
                result = cbm_type_slice(self.arena, result);
            }
        }
        result
    }
}

/// # Safety
///
/// C supplies a live arena and name tables. A non-null registry or string
/// pointer is readable for the duration of the parse.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_parse_signature_text(
    arena: *mut c_void,
    text: *const c_char,
    parent_class: *const c_char,
    module: *const c_char,
    registry: *const TypeRegistry,
    names: &SignatureNames,
) -> Type {
    // SAFETY: All non-null input strings are borrowed from the native caller.
    unsafe {
        if text.is_null() {
            return cbm_type_unknown();
        }
        let bytes = |ptr| CStr::from_ptr(ptr).to_bytes();
        Parser {
            arena,
            registry,
            names,
            parent_class: (!parent_class.is_null()).then(|| bytes(parent_class)),
            module: (!module.is_null()).then(|| bytes(module)),
        }
        .parse(bytes(text))
    }
}
