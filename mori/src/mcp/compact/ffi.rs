//! C callers own the buffer and free finished strings with free().
use super::{encode, header, json, table::Table, text};
use crate::ffi_output::{write, written};
use std::borrow::Cow;
use std::ffi::{CStr, c_char};
use std::ptr::{self, null, null_mut};
use std::slice;

type Text = *const c_char;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Buffer {
    data: *mut c_char,
    len: usize,
    cap: usize,
    oom: bool,
}

impl Buffer {
    fn append(&mut self, value: &[u8]) {
        if self.oom || value.is_empty() {
            return;
        }
        let Some(size) = self
            .len
            .checked_add(value.len())
            .and_then(|n| n.checked_add(1))
        else {
            self.oom = true;
            return;
        };
        // SAFETY: The buffer owns its malloc allocation. The input does not overlap it.
        unsafe {
            if size > self.cap {
                let Some(cap) = size.max(1024).checked_next_power_of_two()
                else {
                    self.oom = true;
                    return;
                };
                let data = libc::realloc(self.data.cast(), cap).cast::<c_char>();
                if data.is_null() {
                    self.oom = true;
                    return;
                }
                self.data = data;
                self.cap = cap;
            }
            let start = self.data.add(self.len);
            ptr::copy_nonoverlapping(value.as_ptr().cast(), start, value.len());
            self.len = size - 1;
            *self.data.add(self.len) = 0;
            written(start, value.len() + 1);
        }
    }
}

unsafe fn bytes<'a>(s: Text) -> &'a [u8] {
    if s.is_null() {
        return &[];
    }
    // SAFETY: The caller lends a terminated string until the call returns.
    unsafe { CStr::from_ptr(s) }.to_bytes()
}

pub(crate) fn owned(value: &[u8]) -> *mut c_char {
    // SAFETY: Allocate space for the payload and a terminator.
    unsafe {
        let data = libc::malloc(value.len() + 1).cast::<c_char>();
        if !data.is_null() {
            ptr::copy_nonoverlapping(value.as_ptr().cast(), data, value.len());
            *data.add(value.len()) = 0;
            written(data, value.len() + 1);
        }
        data
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_sb_init(sb: *mut Buffer) {
    // SAFETY: Caller supplies uninitialized buffer storage.
    unsafe { write(sb, Buffer::default()) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_sb_append_n(sb: &mut Buffer, s: Text, n: usize) {
    if !s.is_null() && n != 0 {
        // SAFETY: Caller lends n input bytes and the initialized buffer.
        unsafe {
            sb.append(slice::from_raw_parts(s.cast(), n));
            written(sb, 1);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_sb_append(sb: &mut Buffer, s: Text) {
    // SAFETY: Caller lends the string and buffer.
    unsafe {
        sb.append(bytes(s));
        written(sb, 1);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_sb_free(sb: &mut Buffer) {
    // SAFETY: Release the unique allocation before resetting the buffer.
    unsafe {
        libc::free(sb.data.cast());
        cbm_sb_init(sb);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_sb_finish(sb: &mut Buffer) -> *mut c_char {
    // SAFETY: Transfer the allocation to the caller unless growth failed.
    unsafe {
        if sb.oom {
            cbm_sb_free(sb);
            return null_mut();
        }
        let data = sb.data;
        cbm_sb_init(sb);
        if data.is_null() { owned(&[]) } else { data }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_output_encode_text(
    data: Text,
    n: usize,
    out: *mut *mut c_char,
    len: *mut usize,
) -> bool {
    if out.is_null() || len.is_null() || data.is_null() && n != 0 {
        return false;
    }
    // SAFETY: Caller lends n bytes and two writable outputs.
    unsafe {
        write(out, null_mut());
        write(len, n);
        if n == 0 {
            return true;
        }
        if let Cow::Owned(s) = encode(slice::from_raw_parts(data.cast(), n)) {
            let encoded = owned(s.as_bytes());
            if encoded.is_null() {
                return false;
            }
            write(out, encoded);
            write(len, s.len());
        }
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_json_to_tree(json: Text) -> *mut c_char {
    // SAFETY: Caller lends the JSON string through rendering.
    json::tree(unsafe { bytes(json) })
        .map_or(null_mut(), |s| owned(s.as_bytes()))
}

unsafe fn emit(
    sb: &mut Buffer,
    key: Option<Text>,
    first: bool,
    value: &[u8],
    string: bool,
) {
    let mut out = String::new();
    if let Some(key) = key {
        // SAFETY: A supplied key lives through the call.
        text(&mut out, unsafe { bytes(key) }, true);
        out.push_str(": ");
    } else if !first {
        out.push(' ');
    }
    if string {
        text(&mut out, value, false);
    } else {
        out.push_str(&String::from_utf8_lossy(value));
    }
    if key.is_some() {
        out.push('\n');
    }
    sb.append(out.as_bytes());
    // SAFETY: All buffer fields are initialized.
    unsafe {
        written(sb, 1);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_tree_cell_real(sb: &mut Buffer, val: f64, first: bool) {
    let mut buf = [0; 48];
    // SAFETY: snprintf writes at most the buffer size, including the terminator.
    unsafe {
        libc::snprintf(buf.as_mut_ptr(), buf.len(), c"%.4g".as_ptr(), val);
        emit(sb, None, first, bytes(buf.as_ptr()), false);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_tree_row_begin(sb: &mut Buffer) {
    // SAFETY: Caller lends an initialized buffer.
    unsafe {
        cbm_sb_append(sb, c"  ".as_ptr());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_tree_row_end(sb: &mut Buffer) {
    // SAFETY: Caller lends an initialized buffer.
    unsafe {
        cbm_sb_append(sb, c"\n".as_ptr());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_tree_scalar_str(sb: &mut Buffer, key: Text, val: Text) {
    // SAFETY: Caller lends the buffer and any strings through this call.
    unsafe {
        emit(sb, Some(key), true, bytes(val), true);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_tree_scalar_int(sb: &mut Buffer, key: Text, val: i64) {
    // SAFETY: Caller lends the buffer and any strings through this call.
    unsafe {
        emit(sb, Some(key), true, val.to_string().as_bytes(), false);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_tree_scalar_bool(
    sb: &mut Buffer,
    key: Text,
    val: bool,
) {
    // SAFETY: Caller lends the buffer and any strings through this call.
    unsafe {
        emit(sb, Some(key), true, val.to_string().as_bytes(), false);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_tree_cell_str(sb: &mut Buffer, val: Text, first: bool) {
    // SAFETY: Caller lends the buffer and any strings through this call.
    unsafe {
        emit(sb, None, first, bytes(val), true);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_tree_cell_int(sb: &mut Buffer, val: i64, first: bool) {
    // SAFETY: Caller lends the buffer and any strings through this call.
    unsafe {
        emit(sb, None, first, val.to_string().as_bytes(), false);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_tree_cell_bool(
    sb: &mut Buffer,
    val: bool,
    first: bool,
) {
    // SAFETY: Caller lends the buffer and any strings through this call.
    unsafe {
        emit(sb, None, first, val.to_string().as_bytes(), false);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_tree_table_header(
    sb: &mut Buffer,
    key: Text,
    rows: i32,
    cols: *const Text,
    n: i32,
) {
    let mut out = String::new();
    // SAFETY: The caller lends the column array and strings through this call.
    unsafe {
        let names: Vec<_> =
            (0..n).map(|i| bytes(*cols.add(i as usize))).collect();
        header(&mut out, bytes(key), rows, &names);
        sb.append(out.as_bytes());
        written(sb, 1);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_tree_table_rows_profiled(
    sb: *mut Buffer,
    key: Text,
    rows: i32,
    cols: *const Text,
    n: i32,
    cells: *const Text,
    strings: *const bool,
    prefixes: *const bool,
) {
    if sb.is_null()
        || key.is_null()
        || cols.is_null()
        || cells.is_null()
        || rows < 0
        || n < 0
    {
        return;
    }
    let n = n as usize;
    let Some(count) = n.checked_mul(rows as usize) else {
        return;
    };
    // SAFETY: Callers supply n columns, rows*n cells and optional n-element masks.
    unsafe {
        let names: Vec<_> = slice::from_raw_parts(cols, n)
            .iter()
            .map(|&s| bytes(s))
            .collect();
        let data: Vec<_> = slice::from_raw_parts(cells, count)
            .iter()
            .map(|&s| (!s.is_null()).then(|| bytes(s)))
            .collect();
        let mask = |p: *const bool| {
            if p.is_null() {
                &[][..]
            } else {
                slice::from_raw_parts(p, n)
            }
        };
        let table = Table {
            key: bytes(key),
            rows,
            cols: &names,
            cells: &data,
            strings: mask(strings),
            prefixes: mask(prefixes),
        };
        (*sb).append(table.output().as_bytes());
        written(sb, 1);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_tree_table_rows_typed(
    sb: *mut Buffer,
    key: Text,
    rows: i32,
    cols: *const Text,
    n: i32,
    cells: *const Text,
    strings: *const bool,
) {
    // SAFETY: Same table contract without prefix compression.
    unsafe {
        cbm_tree_table_rows_profiled(
            sb,
            key,
            rows,
            cols,
            n,
            cells,
            strings,
            null(),
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_tree_table_rows(
    sb: *mut Buffer,
    key: Text,
    rows: i32,
    cols: *const Text,
    n: i32,
    cells: *const Text,
) {
    // SAFETY: Same table contract with every cell a string.
    unsafe {
        cbm_tree_table_rows_typed(sb, key, rows, cols, n, cells, null());
    }
}
