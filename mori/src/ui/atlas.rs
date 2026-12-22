//! Shared pieces of the atlas producers written in Rust: rows and JSON that
//! match what the C producers in `src/ui` print, and strings C can free.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::panic::{self, AssertUnwindSafe};
use std::ptr::{self, NonNull};
use std::time::SystemTime;

use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Connection, Row, ffi};
use serde::ser::Error as _;
use serde::{Serialize, Serializer};

use crate::ffi_output;
use crate::snippet_window::response::JsonFormatter;

/// `CBM_MEM_CLASS_OTHER`, the class of every string these producers return.
const CLASS_OTHER: c_int = 0;

unsafe extern "C" {
    fn cbm_alloc(class: c_int, bytes: usize) -> *mut c_void;
    fn cbm_free(class: c_int, block: *mut c_void);
    fn cbm_store_get_db(store: *mut c_void) -> *mut ffi::sqlite3;
}

/// A NUL-terminated string in the memory core, so the core counts it.
pub(super) struct OtherText {
    text: NonNull<c_char>,
    len: usize,
}

// SAFETY: this value owns the block, and the memory core frees from any thread.
unsafe impl Send for OtherText {}

impl OtherText {
    pub(super) fn new(bytes: &[u8]) -> Option<Self> {
        let len = bytes.len();
        // SAFETY: the block holds the bytes and their terminator.
        unsafe {
            let block = NonNull::new(cbm_alloc(CLASS_OTHER, len + 1))?;
            let text = block.cast::<u8>();
            ptr::copy_nonoverlapping(bytes.as_ptr(), text.as_ptr(), len);
            text.add(len).write(0);
            ffi_output::written(text.as_ptr(), len + 1);
            Some(Self {
                text: text.cast(),
                len,
            })
        }
    }

    /// Take a string a C producer returned. NULL is `None`.
    ///
    /// # Safety
    /// A non-null `text` is NUL terminated, in the OTHER class, and unowned.
    pub(super) unsafe fn from_c(text: *mut c_char) -> Option<Self> {
        let text = NonNull::new(text)?;
        // SAFETY: the caller passes a live C string.
        let len = unsafe { CStr::from_ptr(text.as_ptr()) }.count_bytes();
        Some(Self { text, len })
    }

    pub(super) fn bytes(&self) -> &[u8] {
        // SAFETY: the block holds `len` initialized bytes.
        unsafe {
            std::slice::from_raw_parts(self.text.as_ptr().cast(), self.len)
        }
    }

    fn into_raw(self) -> *mut c_char {
        std::mem::ManuallyDrop::new(self).text.as_ptr()
    }
}

impl Drop for OtherText {
    fn drop(&mut self) {
        // SAFETY: this value owns the block.
        unsafe { cbm_free(CLASS_OTHER, self.text.as_ptr().cast()) };
    }
}

/// Give C a producer's reply to free. `None` and a panic are NULL.
pub(super) fn reply_to_c(
    produce: impl FnOnce() -> Option<Vec<u8>>,
) -> *mut c_char {
    panic::catch_unwind(AssertUnwindSafe(produce))
        .ok()
        .flatten()
        .and_then(|reply| OtherText::new(&reply))
        .map_or(ptr::null_mut(), OtherText::into_raw)
}

/// Borrow a C string argument. NULL is `None`.
///
/// # Safety
/// A non-null `text` is NUL terminated and outlives `'a`.
pub(super) unsafe fn c_bytes<'a>(text: *const c_char) -> Option<&'a [u8]> {
    // SAFETY: the caller passes a live C string.
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) }.to_bytes())
}

/// A store the caller keeps open, borrowed by one producer.
#[derive(Clone, Copy)]
pub(super) struct Store(NonNull<c_void>);

impl Store {
    /// # Safety
    /// A non-null `store` stays open, on this thread, through the last use.
    pub(super) unsafe fn borrow(store: *mut c_void) -> Option<Self> {
        NonNull::new(store).map(Self)
    }

    pub(super) fn raw(self) -> *mut c_void {
        self.0.as_ptr()
    }

    /// The store's connection. Dropping it leaves the store open.
    pub(super) fn db(self) -> Option<Connection> {
        // SAFETY: borrow() requires an open store.
        let db = unsafe { cbm_store_get_db(self.raw()) };
        if db.is_null() {
            return None;
        }
        // SAFETY: the store keeps the handle open, and rusqlite does not
        // close a connection it did not open.
        unsafe { Connection::from_handle(db) }.ok()
    }
}

/// Text that C holds as bytes. JSON output fails when it is not UTF-8, as
/// yyjson's writer does.
#[derive(Clone, Default, PartialEq)]
pub(super) struct Text(pub(super) Vec<u8>);

impl Text {
    /// The first `max` bytes, as `snprintf` keeps in a buffer of `max + 1`.
    /// The cut can fall inside a character.
    pub(super) fn cut(bytes: &[u8], max: usize) -> Self {
        Self(bytes[..bytes.len().min(max)].to_vec())
    }
}

impl Serialize for Text {
    fn serialize<S: Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        std::str::from_utf8(&self.0)
            .map_err(S::Error::custom)?
            .serialize(serializer)
    }
}

/// Compact JSON with yyjson's escapes. `None` when a text is not UTF-8.
pub(super) fn json(value: &impl Serialize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut writer =
        serde_json::Serializer::with_formatter(&mut out, JsonFormatter);
    value.serialize(&mut writer).ok()?;
    Some(out)
}

/// `yyjson_get_int`: an integer cast to C `int`, and 0 for anything else.
pub(super) fn json_int(object: &serde_json::Value, key: &str) -> i32 {
    let value = &object[key];
    value
        .as_i64()
        .or_else(|| value.as_u64().map(|value| value as i64))
        .unwrap_or(0) as i32
}

/// Bind bytes as text, as `sqlite3_bind_text` does without a UTF-8 check.
pub(super) fn sql_text(bytes: &[u8]) -> ToSqlOutput<'_> {
    ToSqlOutput::Borrowed(ValueRef::Text(bytes))
}

/// A text column up to its first NUL. `None` when it is NULL.
pub(super) fn column<'a>(row: &'a Row<'_>, index: usize) -> Option<&'a [u8]> {
    match row.get_ref(index).ok()? {
        ValueRef::Text(text) | ValueRef::Blob(text) => {
            text.split(|&byte| byte == 0).next()
        }
        _ => None,
    }
}

/// An integer column, 0 when it is NULL.
pub(super) fn int(row: &Row<'_>, index: usize) -> i64 {
    match row.get_ref(index) {
        Ok(ValueRef::Integer(value)) => value,
        Ok(ValueRef::Real(value)) => value as i64,
        _ => 0,
    }
}

/// Seconds since the epoch.
pub(super) fn now() -> i64 {
    SystemTime::UNIX_EPOCH
        .elapsed()
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}
