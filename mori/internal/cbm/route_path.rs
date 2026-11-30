//! Give client calls, handlers, and OpenAPI operations the same Route QN.

use std::ffi::{c_char, c_void};

unsafe extern "C" {
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
}

fn identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// # Safety
/// A non-null input must be NUL-terminated. A non-null output must be writable
/// for `capacity` bytes. The C API writes into the caller's buffer and returns
/// the same output pointer.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_route_canon_path(
    input: *const c_char,
    output: *mut c_char,
    capacity: usize,
) -> *const c_char {
    if output.is_null() || capacity == 0 {
        return output;
    }
    let mut input = input.cast::<u8>();
    let mut written = 0;
    let mut at_segment_start = true;
    let last = capacity - 1;
    // SAFETY: The caller supplies the NUL-terminated input and writable output.
    // Look ahead only at a non-NUL byte and reserve space for the terminator.
    unsafe {
        if !input.is_null() {
            while written < last && *input != 0 {
                let byte = *input;
                let delimiter = match byte {
                    b':' if at_segment_start
                        && identifier_byte(*input.add(1)) =>
                    {
                        Some((1, b':'))
                    }
                    b'{' => Some((1, b'}')),
                    b'<' => Some((1, b'>')),
                    b'$' if *input.add(1) == b'{' => Some((2, b'}')),
                    _ => None,
                };
                if let Some((width, end)) = delimiter {
                    input = input.add(width);
                    if end == b':' {
                        while identifier_byte(*input) {
                            input = input.add(1);
                        }
                    } else {
                        while *input != 0 && *input != end && *input != b'/' {
                            input = input.add(1);
                        }
                        if *input == end {
                            input = input.add(1);
                        }
                    }
                    if last - written < 2 {
                        break;
                    }
                    output.add(written).write(b'{' as c_char);
                    output.add(written + 1).write(b'}' as c_char);
                    written += 2;
                    at_segment_start = false;
                } else {
                    output.add(written).write(byte as c_char);
                    written += 1;
                    at_segment_start = byte == b'/';
                    input = input.add(1);
                }
            }
        }
        output.add(written).write(0);
        cbm_ffi_mark_written(output.cast(), written + 1);
    }
    output
}
