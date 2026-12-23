//! The two reply formats of the graph tools: the compact tree, which the C
//! emitter writes, and JSON as yyjson writes it.

use std::borrow::Cow;
use std::ffi::{CStr, CString, c_char, c_double, c_int, c_longlong};
use std::ptr;

use serde_json::Value as Scalar;
use serde_json::value::RawValue;

use crate::ffi_output::{self, c_str};
use crate::file_outline::request::TreeBuffer;
use crate::project_response::encode_text;
use crate::request::{lend, native, optional};
use crate::ui_atlas_graph::json::{J, real, string as quote};

pub(crate) enum Value<'a> {
    Text(Cow<'a, CStr>),
    Int(i64),
    Bool(bool),
}

impl From<i64> for Value<'_> {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<usize> for Value<'_> {
    fn from(value: usize) -> Self {
        Self::Int(value as i64)
    }
}

impl From<bool> for Value<'_> {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl<'a> From<&'a CStr> for Value<'a> {
    fn from(value: &'a CStr) -> Self {
        Self::Text(Cow::Borrowed(value))
    }
}

impl From<CString> for Value<'_> {
    fn from(value: CString) -> Self {
        Self::Text(Cow::Owned(value))
    }
}

/// Named values that both formats show in the same order.
#[derive(Default)]
pub(crate) struct Fields<'a>(Vec<(&'static CStr, Value<'a>)>);

impl<'a> Fields<'a> {
    pub(crate) fn add(
        &mut self,
        name: &'static CStr,
        value: impl Into<Value<'a>>,
    ) {
        self.0.push((name, value.into()));
    }

    pub(crate) fn add_if(
        &mut self,
        condition: bool,
        name: &'static CStr,
        value: impl Into<Value<'a>>,
    ) {
        if condition {
            self.add(name, value);
        }
    }
}

/// "start-end", or nothing for a node without lines.
pub(crate) fn lines(start: c_int, end: c_int) -> CString {
    let text = if start > 0 {
        format!("{start}-{}", end.max(start))
    } else {
        String::new()
    };
    native(&text)
}

pub(crate) struct Tree(TreeBuffer);

impl Tree {
    pub(crate) fn new() -> Self {
        let buffer = TreeBuffer::default();
        // SAFETY: The empty buffer is initialized.
        unsafe { ffi_output::written(&buffer, 1) };
        Self(buffer)
    }

    pub(crate) fn append(&mut self, text: &str) {
        self.append_bytes(text.as_bytes());
    }

    pub(crate) fn append_bytes(&mut self, text: &[u8]) {
        ffi_output::bytes(text);
        // SAFETY: C copies exactly these bytes into the live buffer.
        unsafe {
            cbm_sb_append_n(&mut self.0, text.as_ptr().cast(), text.len());
        }
    }

    pub(crate) fn header(
        &mut self,
        name: &CStr,
        rows: usize,
        columns: &[*const c_char],
    ) {
        let (columns, count) = lend(columns);
        // SAFETY: C reads `count` live names and copies them.
        unsafe {
            cbm_tree_table_header(
                &mut self.0,
                c_str(name),
                rows as c_int,
                columns,
                count,
            );
        }
    }

    /// A table whose marked `prefixed` columns may share a directory of common
    /// prefixes. Columns not in `strings` hold literals.
    ///
    /// # Safety
    /// Every cell and column name is NULL or a live terminated string.
    pub(crate) unsafe fn profiled(
        &mut self,
        name: &CStr,
        columns: &[*const c_char],
        cells: &[*const c_char],
        strings: Option<&[bool]>,
        prefixed: &[bool],
    ) {
        let rows = cells.len() / columns.len();
        let (columns, count) = lend(columns);
        // SAFETY: The caller supplies live strings, and each flag array has
        // one flag per column.
        unsafe {
            cbm_tree_table_rows_profiled(
                &mut self.0,
                c_str(name),
                rows as c_int,
                columns,
                count,
                lend_cells(cells),
                strings.map_or(ptr::null(), |flags| lend(flags).0),
                lend(prefixed).0,
            );
        }
    }

    pub(crate) fn text(&mut self, text: &CStr, first: bool) {
        // SAFETY: C copies the live string into the live buffer.
        unsafe { cbm_tree_cell_str(&mut self.0, c_str(text), first) };
    }

    pub(crate) fn int(&mut self, value: c_int) {
        self.append(&format!(" {value}"));
    }

    pub(crate) fn real(&mut self, value: f64) {
        // SAFETY: C formats the number into the live buffer.
        unsafe { cbm_tree_cell_real(&mut self.0, value, false) };
    }

    pub(crate) fn fields(&mut self, fields: &Fields<'_>) {
        for (name, value) in &fields.0 {
            let name = c_str(name);
            // SAFETY: C copies the live strings into the live buffer.
            unsafe {
                match value {
                    Value::Text(text) => {
                        cbm_tree_scalar_str(&mut self.0, name, c_str(text));
                    }
                    Value::Int(value) => {
                        cbm_tree_scalar_int(&mut self.0, name, *value);
                    }
                    Value::Bool(value) => {
                        cbm_tree_scalar_bool(&mut self.0, name, *value);
                    }
                }
            }
        }
    }

    /// One stored property as one cell. A list or an object is its JSON.
    pub(crate) fn property(&mut self, value: Option<&RawValue>) {
        let Some(value) = value.map(RawValue::get) else {
            return self.text(c"", false);
        };
        match J::parse_scalar(value) {
            Some(J::Str(text)) => {
                let text = text.split(|byte| *byte == 0).next();
                let text = CString::new(text.unwrap_or_default());
                self.text(&text.expect("cut at the NUL"), false);
            }
            Some(J::Bool(value)) => self.append(&format!(" {value}")),
            // The C reader kept the low 32 bits.
            Some(J::Int(value)) => self.int(value as c_int),
            Some(J::Uint(value)) => self.int(value as c_int),
            Some(J::Real(value)) => self.real(value),
            Some(J::Null) => self.text(c"", false),
            _ => {
                let json = CString::new(compact(value, false));
                self.text(&json.expect("JSON escapes NUL"), false);
            }
        }
    }

    /// `None` when C ran out of memory.
    pub(crate) fn finish(self) -> Option<CString> {
        if self.0.oom {
            return None;
        }
        // SAFETY: The buffer owns its terminated text until it is dropped.
        Some(unsafe { optional(self.0.data) }.unwrap_or(c"").to_owned())
    }
}

/// Row cells can pass the `int` count that [`lend`] checks.
fn lend_cells(cells: &[*const c_char]) -> *const *const c_char {
    ffi_output::rows(cells);
    cells.as_ptr()
}

/// A JSON writer. Text gets the output encoding of `encode_text`.
#[derive(Default)]
pub(crate) struct Json(Vec<u8>);

impl Json {
    pub(crate) fn object() -> Self {
        Self(vec![b'{'])
    }

    fn separate(&mut self) {
        // A value never ends in one of these bytes: a string ends in a quote.
        if !matches!(self.0.last(), None | Some(b'[' | b'{' | b':')) {
            self.0.push(b',');
        }
    }

    pub(crate) fn open(&mut self, bracket: u8) {
        self.separate();
        self.0.push(bracket);
    }

    pub(crate) fn close(&mut self, bracket: u8) {
        self.0.push(bracket);
    }

    pub(crate) fn key(&mut self, name: &CStr) {
        self.text(name);
        self.0.push(b':');
    }

    pub(crate) fn text(&mut self, text: &CStr) {
        self.separate();
        let text = encode_text(text).expect("encode output text");
        quote(text.as_bytes(), &mut self.0).expect("encoded text is UTF-8");
    }

    pub(crate) fn texts<'a>(
        &mut self,
        items: impl IntoIterator<Item = &'a CStr>,
    ) {
        self.open(b'[');
        items.into_iter().for_each(|item| self.text(item));
        self.close(b']');
    }

    pub(crate) fn int(&mut self, value: impl Into<i64>) {
        self.raw(value.into().to_string().as_bytes());
    }

    pub(crate) fn real(&mut self, value: f64) {
        self.raw(real(value).expect("a finite number").as_bytes());
    }

    pub(crate) fn raw(&mut self, json: &[u8]) {
        self.separate();
        self.0.extend(json);
    }

    pub(crate) fn fields(&mut self, fields: &Fields<'_>) {
        for (name, value) in &fields.0 {
            self.key(name);
            match value {
                Value::Text(text) => self.text(text),
                Value::Int(value) => self.int(*value),
                Value::Bool(value) => self.raw(value.to_string().as_bytes()),
            }
        }
    }

    pub(crate) fn property(&mut self, value: Option<&RawValue>) {
        let value = value.map_or("null", RawValue::get);
        self.raw(&compact(value, true));
    }

    /// Close the outer object.
    pub(crate) fn finish(mut self) -> Option<CString> {
        self.close(b'}');
        CString::new(self.0).ok()
    }
}

/// Rewrite valid JSON as yyjson writes it. The scan does not recurse, because
/// a request thread has a stack of 256 KiB. With `encode`, text gets the
/// output encoding; it is valid UTF-8, so only a reserved prefix changes.
fn compact(json: &str, encode: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(json.len());
    let mut rest = json;
    while let Some(first) = rest.chars().next() {
        if !matches!(first, '"' | '-' | '0'..='9') {
            // Brackets, separators and the letters of true, false and null.
            if !first.is_ascii_whitespace() {
                out.push(first as u8);
            }
            rest = &rest[first.len_utf8()..];
            continue;
        }
        let mut scalars =
            serde_json::Deserializer::from_str(rest).into_iter::<Scalar>();
        let value = scalars.next().expect("a scalar").expect("valid JSON");
        let (token, tail) = rest.split_at(scalars.byte_offset());
        if let Scalar::String(text) = value {
            let reserved =
                text.starts_with("@bytes:") || text.starts_with("@utf8:");
            let prefix = if encode && reserved { "@utf8:" } else { "" };
            quote(format!("{prefix}{text}").as_bytes(), &mut out)
                .expect("the text is UTF-8");
        } else {
            let number = J::parse_scalar(token).and_then(|n| n.write());
            out.extend(number.expect("a finite number"));
        }
        rest = tail;
    }
    out
}

unsafe extern "C" {
    fn cbm_sb_append_n(tree: *mut TreeBuffer, text: *const c_char, len: usize);
    fn cbm_tree_scalar_str(
        tree: *mut TreeBuffer,
        key: *const c_char,
        text: *const c_char,
    );
    fn cbm_tree_scalar_int(
        tree: *mut TreeBuffer,
        key: *const c_char,
        value: c_longlong,
    );
    fn cbm_tree_scalar_bool(
        tree: *mut TreeBuffer,
        key: *const c_char,
        value: bool,
    );
    fn cbm_tree_table_header(
        tree: *mut TreeBuffer,
        key: *const c_char,
        rows: c_int,
        columns: *const *const c_char,
        column_count: c_int,
    );
    fn cbm_tree_table_rows_profiled(
        tree: *mut TreeBuffer,
        key: *const c_char,
        rows: c_int,
        columns: *const *const c_char,
        column_count: c_int,
        cells: *const *const c_char,
        strings: *const bool,
        prefixed: *const bool,
    );
    fn cbm_tree_cell_str(
        tree: *mut TreeBuffer,
        text: *const c_char,
        first: bool,
    );
    fn cbm_tree_cell_real(tree: *mut TreeBuffer, value: c_double, first: bool);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_json_is_rewritten_as_yyjson_writes_it() {
        let json = r#" { "a" : [ 1.50 , -0, 1e2, 18446744073709551616 ],
            "@utf8:k":"@bytes:v", "n":[true,null,"\u0000\u001fé\/"] } "#;
        let same = r#"{"a":[1.5,0,100.0,18446744073709552000.0],"#;
        let tail = r#""n":[true,null,"\u0000\u001Fé/"]}"#;
        assert_eq!(
            String::from_utf8(compact(json, false)).unwrap(),
            format!(r#"{same}"@utf8:k":"@bytes:v",{tail}"#)
        );
        assert_eq!(
            String::from_utf8(compact(json, true)).unwrap(),
            format!(r#"{same}"@utf8:@utf8:k":"@utf8:@bytes:v",{tail}"#)
        );
    }

    #[test]
    fn deep_properties_fit_the_stack_of_a_request_thread() {
        let depth = 100_000;
        let json = format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                let raw: &RawValue = serde_json::from_str(&json).unwrap();
                let mut tree = Tree::new();
                tree.property(Some(raw));
                assert_eq!(tree.finish().unwrap().count_bytes(), json.len() + 1);
                let mut out = Json::object();
                out.key(c"deep");
                out.property(Some(raw));
                let out = out.finish().unwrap();
                assert_eq!(out.count_bytes(), json.len() + 9);
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
