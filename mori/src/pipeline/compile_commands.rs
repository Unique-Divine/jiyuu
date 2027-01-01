//! Parse compile_commands.json into the existing C-owned path and flag arrays.

use crate::ffi_output;
use crate::pkgmap::json::{Document, Value};
use std::borrow::Cow;
use std::ffi::{CStr, c_char, c_int};
use std::{ptr, slice};

const PATH_LIMIT: usize = 4095;
const MAX_COMMAND_ARGS: usize = 256;

#[repr(C)]
#[derive(Clone, Copy)]
struct CompileFlags {
    include_paths: *mut *mut c_char,
    include_count: c_int,
    defines: *mut *mut c_char,
    define_count: c_int,
    standard: [u8; 32],
}

fn split_command(command: &[u8], limit: usize) -> Vec<Vec<u8>> {
    let mut tokens = Vec::new();
    let mut token = Vec::new();
    let mut quote = None;
    for &byte in command {
        match quote {
            Some(delimiter) if byte == delimiter => quote = None,
            None if matches!(byte, b'\'' | b'"') => quote = Some(byte),
            None if matches!(byte, b' ' | b'\t') => {
                if !token.is_empty() {
                    tokens.push(std::mem::take(&mut token));
                    if tokens.len() == limit {
                        return tokens;
                    }
                }
            }
            _ if token.len() < PATH_LIMIT => token.push(byte),
            _ => {}
        }
    }
    if !token.is_empty() {
        tokens.push(token);
    }
    tokens
}

fn resolve_path<'a>(path: &'a [u8], directory: &[u8]) -> Cow<'a, [u8]> {
    if path.starts_with(b"/") || directory.is_empty() {
        return Cow::Borrowed(path);
    }
    Cow::Owned(
        directory
            .iter()
            .copied()
            .chain(*b"/")
            .chain(path.iter().copied())
            .take(PATH_LIMIT)
            .collect(),
    )
}

pub(crate) fn malloc_string(bytes: &[u8]) -> *mut c_char {
    unsafe {
        let out = libc::malloc(bytes.len() + 1).cast::<u8>();
        if !out.is_null() {
            ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len());
            out.add(bytes.len()).write(0);
            ffi_output::written(out, bytes.len() + 1);
        }
        out.cast()
    }
}

fn calloc_array<T>(count: usize) -> *mut T {
    unsafe { libc::calloc(count, std::mem::size_of::<T>()).cast() }
}

fn extract_flags(args: &[Option<&[u8]>], directory: &[u8]) -> *mut CompileFlags {
    let out = calloc_array::<CompileFlags>(1);
    if out.is_null() {
        return out;
    }
    let mut flags = CompileFlags {
        include_paths: calloc_array(args.len()),
        include_count: 0,
        defines: calloc_array(args.len()),
        define_count: 0,
        standard: [0; 32],
    };
    if !args.is_empty()
        && (flags.include_paths.is_null() || flags.defines.is_null())
    {
        unsafe {
            libc::free(flags.include_paths.cast());
            libc::free(flags.defines.cast());
            libc::free(out.cast());
        }
        return ptr::null_mut();
    }

    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        let Some(arg) = arg else {
            continue;
        };
        let include = if let Some(path) = arg.strip_prefix(b"-I") {
            let path = if path.is_empty() {
                args.next().flatten().unwrap_or_default()
            } else {
                path
            };
            (!path.is_empty()).then_some(Some(path))
        } else if arg == b"-isystem" {
            // The C ABI keeps a null include slot for an explicit null operand.
            args.next()
        } else {
            None
        };
        if let Some(path) = include {
            unsafe {
                ffi_output::write(
                    flags.include_paths.add(flags.include_count as usize),
                    path.map_or(ptr::null_mut(), |path| {
                        malloc_string(&resolve_path(path, directory))
                    }),
                );
            }
            flags.include_count += 1;
        } else if let Some(define) = arg.strip_prefix(b"-D") {
            let define = if define.is_empty() {
                args.next().flatten().unwrap_or_default()
            } else {
                define
            };
            if !define.is_empty() {
                unsafe {
                    ffi_output::write(
                        flags.defines.add(flags.define_count as usize),
                        malloc_string(define),
                    );
                }
                flags.define_count += 1;
            }
        } else if let Some(standard) = arg.strip_prefix(b"-std=") {
            let len = standard.len().min(flags.standard.len() - 1);
            flags.standard[..len].copy_from_slice(&standard[..len]);
            flags.standard[len] = 0;
        }
    }
    unsafe { ffi_output::write(out, flags) };
    out
}

fn compile_entry(
    entry: Value<'_>,
    repo: &[u8],
) -> Option<(*mut c_char, *mut CompileFlags)> {
    let file = entry.get(c"file").string()?;
    let directory = entry.get(c"directory").string().unwrap_or_default();
    let split;
    let args: Vec<_> = if let Some(args) = entry.get(c"arguments").array() {
        args.filter_map(Value::string)
            .take(MAX_COMMAND_ARGS)
            .map(Some)
            .collect()
    } else {
        split = split_command(entry.get(c"command").string()?, MAX_COMMAND_ARGS);
        split.iter().map(|token| Some(token.as_slice())).collect()
    };
    if args.is_empty() {
        return None;
    }
    let path = resolve_path(file, directory);
    let relative = path[..path.len().min(PATH_LIMIT)]
        .strip_prefix(repo)?
        .strip_prefix(b"/")?;
    let flags = extract_flags(&args, directory);
    (!flags.is_null()).then(|| (malloc_string(relative), flags))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_split_command(
    command: *const c_char,
    out: *mut *mut c_char,
    max_out: c_int,
) -> c_int {
    if command.is_null() || out.is_null() || max_out <= 0 {
        return 0;
    }
    let tokens = split_command(
        unsafe { CStr::from_ptr(command) }.to_bytes(),
        max_out as usize,
    );
    for (index, token) in tokens.iter().enumerate() {
        unsafe { ffi_output::write(out.add(index), malloc_string(token)) };
    }
    tokens.len() as c_int
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_extract_flags(
    args: *const *const c_char,
    argc: c_int,
    directory: *const c_char,
) -> *mut CompileFlags {
    let directory = if directory.is_null() {
        &[]
    } else {
        unsafe { CStr::from_ptr(directory) }.to_bytes()
    };
    let args = if argc <= 0 {
        Vec::new()
    } else {
        unsafe { slice::from_raw_parts(args, argc as usize) }
            .iter()
            .map(|&arg| {
                (!arg.is_null())
                    .then(|| unsafe { CStr::from_ptr(arg) }.to_bytes())
            })
            .collect()
    };
    extract_flags(&args, directory)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_compile_flags_free(flags: *mut CompileFlags) {
    if let Some(flags) = unsafe { flags.as_ref() } {
        for (entries, count) in [
            (flags.include_paths, flags.include_count),
            (flags.defines, flags.define_count),
        ] {
            for index in 0..count as usize {
                unsafe { libc::free((*entries.add(index)).cast()) };
            }
            unsafe { libc::free(entries.cast()) };
        }
    }
    unsafe { libc::free(flags.cast()) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_parse_compile_commands(
    json: *const c_char,
    repo: *const c_char,
    out_paths: *mut *mut *mut c_char,
    out_flags: *mut *mut *mut CompileFlags,
) -> c_int {
    if json.is_null()
        || repo.is_null()
        || out_paths.is_null()
        || out_flags.is_null()
    {
        return -1;
    }
    unsafe {
        ffi_output::write(out_paths, ptr::null_mut());
        ffi_output::write(out_flags, ptr::null_mut());
    }
    let json = unsafe { CStr::from_ptr(json) }.to_bytes();
    let Some(doc) = Document::read(json) else {
        return -1;
    };
    let Some(entries) = doc.root().array() else {
        return -1;
    };
    let size = entries.len();
    if size == 0 {
        return 0;
    }
    let paths = calloc_array::<*mut c_char>(size);
    let flags = calloc_array::<*mut CompileFlags>(size);
    if paths.is_null() || flags.is_null() {
        unsafe {
            libc::free(paths.cast());
            libc::free(flags.cast());
        }
        return -1;
    }
    let repo = unsafe { CStr::from_ptr(repo) }.to_bytes();
    let mut count = 0;
    for (path, flag) in entries.filter_map(|entry| compile_entry(entry, repo)) {
        unsafe {
            ffi_output::write(paths.add(count), path);
            ffi_output::write(flags.add(count), flag);
        }
        count += 1;
    }
    unsafe {
        ffi_output::write(out_paths, paths);
        ffi_output::write(out_flags, flags);
    }
    count as c_int
}
