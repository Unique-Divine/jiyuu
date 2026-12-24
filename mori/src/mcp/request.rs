//! The request state that Rust tool handlers read through C.
//!
//! C owns the server: its stores, its cancellation flag and the project
//! directory. A handler borrows them for one call and returns one MCP result.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::marker::PhantomData;
use std::panic::{self, AssertUnwindSafe};
use std::{fmt, ptr};

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;

use crate::ffi_output::{self, c_str};
use crate::snippet_window::response::JsonFormatter;

/// A string allocated by C and released with `free`.
pub(crate) struct Owned(pub(crate) *mut c_char);

impl Owned {
    pub(crate) fn text(&self) -> Option<CString> {
        // SAFETY: C returns a terminated string or NULL.
        unsafe { optional(self.0) }.map(CStr::to_owned)
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: C passed ownership of this block, or NULL.
        unsafe { cbm_result_free(self.0.cast()) };
    }
}

/// # Safety
/// A non-null `text` must be terminated and stay valid for `'a`.
pub(crate) unsafe fn optional<'a>(text: *const c_char) -> Option<&'a CStr> {
    // SAFETY: The caller supplies a live terminated string.
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) })
}

/// Copy and release a string that C allocated.
///
/// # Safety
/// `text` is NULL or a terminated string that the caller owns.
pub(crate) unsafe fn take(text: *mut c_char) -> Option<CString> {
    Owned(text).text()
}

/// An MCP result owned by C. The dispatcher returns it to the client.
pub(crate) struct Reply(*mut c_char);

impl Reply {
    pub(crate) fn text(text: &CStr) -> Self {
        Self::new(text, false)
    }

    pub(crate) fn error(text: &CStr) -> Self {
        Self::new(text, true)
    }

    /// # Safety
    /// `result` is NULL or an MCP result that the caller owns.
    pub(crate) unsafe fn owned(result: *mut c_char) -> Option<Self> {
        (!result.is_null()).then_some(Self(result))
    }

    /// The result for a C caller, which frees it.
    pub(crate) fn into_raw(self) -> *mut c_char {
        self.0
    }

    /// The reply in the format that the arguments ask for. No JSON means that
    /// memory ran out.
    pub(crate) fn from_json(arguments: &CStr, json: Option<&CStr>) -> Self {
        // SAFETY: C reads both strings and returns an owned result.
        Self(unsafe {
            cbm_mcp_result_from_json(
                c_str(arguments),
                json.map_or(ptr::null(), c_str),
            )
        })
    }

    /// A complete MCP result, already in JSON.
    pub(crate) fn ready(result: &CStr) -> Self {
        // SAFETY: C copies the terminated string.
        Self(unsafe { cbm_mcp_heap_strdup(c_str(result)) })
    }

    fn new(text: &CStr, error: bool) -> Self {
        // SAFETY: C copies the text into the result.
        Self(unsafe { cbm_mcp_text_result(c_str(text), error) })
    }
}

/// Compact JSON with the same escapes as the C writer.
pub(crate) fn to_json(value: &impl Serialize) -> Option<CString> {
    let mut json = Vec::new();
    value
        .serialize(&mut serde_json::Serializer::with_formatter(
            &mut json,
            JsonFormatter,
        ))
        .ok()?;
    CString::new(json).ok()
}

/// A C function that reads `text` stops at an embedded NUL.
pub(crate) fn native(text: &str) -> CString {
    CString::new(text.split('\0').next().unwrap_or_default())
        .expect("truncated at NUL")
}

pub(crate) enum Malformed {
    Json,
    NotAnObject,
}

/// Whether every string and number in valid JSON has a value. yyjson rejects a
/// lone surrogate and an infinite number, which a borrowed value lets through.
/// The scan does not recurse: a request thread has a stack of 256 KiB, and the
/// client chooses the depth.
fn scalars_decode(json: &str) -> bool {
    let mut rest = json;
    while let Some(start) =
        rest.find(|c: char| c == '"' || c == '-' || c.is_ascii_digit())
    {
        rest = &rest[start..];
        let mut scalars =
            serde_json::Deserializer::from_str(rest).into_iter::<Value>();
        if !matches!(scalars.next(), Some(Ok(_))) {
            return false;
        }
        rest = &rest[scalars.byte_offset()..];
    }
    true
}

/// The members of the argument object. As in `yyjson_obj_get`, the first of
/// two equal keys wins.
#[derive(Default)]
pub(crate) struct Arguments<'a>(Vec<(String, &'a RawValue)>);

impl<'a> Arguments<'a> {
    pub(crate) fn parse(json: &'a CStr) -> Result<Self, Malformed> {
        let value: &RawValue = serde_json::from_slice(json.to_bytes())
            .map_err(|_| Malformed::Json)?;
        if !value.get().starts_with('{') {
            return Err(Malformed::NotAnObject);
        }
        if !scalars_decode(value.get()) {
            return Err(Malformed::Json);
        }
        serde_json::from_str(value.get()).map_err(|_| Malformed::Json)
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(key, _)| key.as_str())
    }

    pub(crate) fn get(&self, key: &str) -> Option<&'a RawValue> {
        self.0
            .iter()
            .find_map(|(name, value)| (name == key).then_some(*value))
    }

    /// `cbm_mcp_get_string_arg`: `None` when absent or not a string.
    pub(crate) fn string(&self, key: &str) -> Option<CString> {
        self.get(key).and_then(string).map(|text| native(&text))
    }

    /// `cbm_mcp_get_int_arg`: anything but an integer in range is `default`.
    pub(crate) fn int(&self, key: &str, default: c_int) -> c_int {
        let digits = self.get(key).map(RawValue::get);
        digits.and_then(|text| text.parse().ok()).unwrap_or(default)
    }

    /// `cbm_mcp_get_bool_arg`: only `true` is set.
    pub(crate) fn flag(&self, key: &str) -> bool {
        self.get(key).and_then(boolean).unwrap_or(false)
    }
}

impl<'de> Deserialize<'de> for Arguments<'de> {
    fn deserialize<D: Deserializer<'de>>(json: D) -> Result<Self, D::Error> {
        struct Members;
        impl<'de> Visitor<'de> for Members {
            type Value = Arguments<'de>;

            fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                out.write_str("an argument object")
            }

            fn visit_map<M: MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Self::Value, M::Error> {
                let mut members = Vec::new();
                while let Some(member) = map.next_entry()? {
                    members.push(member);
                }
                Ok(Arguments(members))
            }
        }
        json.deserialize_map(Members)
    }
}

/// A document that yyjson accepts.
pub(crate) fn document(json: &CStr) -> Option<&RawValue> {
    let value: &RawValue = serde_json::from_slice(json.to_bytes()).ok()?;
    scalars_decode(value.get()).then_some(value)
}

/// The items of a JSON array.
pub(crate) fn elements(value: &RawValue) -> Option<Vec<&RawValue>> {
    serde_json::from_str(value.get()).ok()
}

pub(crate) fn string(value: &RawValue) -> Option<String> {
    serde_json::from_str(value.get()).ok()
}

/// An integer as `yyjson_get_sint` reads it: values above `i64::MAX` wrap.
pub(crate) fn integer(value: &RawValue) -> Option<i64> {
    let digits = value.get();
    digits
        .parse()
        .ok()
        .or_else(|| digits.parse::<u64>().ok().map(|n| n as i64))
}

pub(crate) fn boolean(value: &RawValue) -> Option<bool> {
    serde_json::from_str(value.get()).ok()
}

/// A graph database that C opened. The server keeps the ones it caches.
pub(crate) struct Store<'a> {
    handle: ptr::NonNull<c_void>,
    owned: bool,
    server: PhantomData<&'a ()>,
}

impl Store<'_> {
    pub(crate) fn as_ptr(&self) -> *mut c_void {
        self.handle.as_ptr()
    }
}

impl Drop for Store<'_> {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: This guard is the only owner of the handle.
            unsafe { cbm_store_close(self.as_ptr()) };
        }
    }
}

pub(crate) struct Request<'a> {
    server: *mut c_void,
    pub(crate) arguments: &'a CStr,
}

impl<'a> Request<'a> {
    pub(crate) fn server(&self) -> *mut c_void {
        self.server
    }

    /// The project argument under any of its accepted names, resolved to an
    /// indexed project name.
    pub(crate) fn project(&self) -> Option<CString> {
        // SAFETY: C reads the terminated arguments and returns an owned string.
        Owned(unsafe { cbm_mcp_resolve_project_arg(c_str(self.arguments)) })
            .text()
    }

    /// The server's store for `project`, or the reply that names what is wrong
    /// with the project. A missing project argument has its own reply.
    pub(crate) fn store(
        &self,
        project: Option<&CStr>,
    ) -> Result<Store<'a>, Reply> {
        self.resolve(cbm_mcp_resolve_tool_store, project)
    }

    /// As [`Request::store`], but every store that does not open has the reply
    /// "project not found or not indexed".
    pub(crate) fn read_store(
        &self,
        project: Option<&CStr>,
    ) -> Result<Store<'a>, Reply> {
        self.resolve(cbm_mcp_resolve_read_store, project)
    }

    fn resolve(
        &self,
        resolve: ResolveStore,
        project: Option<&CStr>,
    ) -> Result<Store<'a>, Reply> {
        let mut error = ptr::null_mut();
        // SAFETY: The dispatcher owns the server for this request. C accepts a
        // NULL project and writes an owned result when it returns NULL.
        let handle = unsafe {
            resolve(self.server, project.map_or(ptr::null(), c_str), &mut error)
        };
        ptr::NonNull::new(handle)
            .map(|handle| Store {
                handle,
                owned: false,
                server: PhantomData,
            })
            .ok_or(Reply(error))
    }

    /// The directory of `project` and the server's store for it. Unlike
    /// [`Request::store`], this does not check that the project has nodes.
    pub(crate) fn root(
        &self,
        project: Option<&CStr>,
    ) -> Result<(CString, Store<'a>), Reply> {
        let project = project.map_or(ptr::null(), c_str);
        // SAFETY: The dispatcher owns the server for this request. C accepts a
        // NULL project and returns owned strings. The server keeps the store.
        unsafe {
            let root = Owned(cbm_mcp_get_project_root(self.server, project));
            let store = ptr::NonNull::new(cbm_mcp_server_store(self.server));
            if let (Some(root), Some(handle)) = (root.text(), store) {
                let store = Store {
                    handle,
                    owned: false,
                    server: PhantomData,
                };
                return Ok((root, store));
            }
            let error =
                cbm_mcp_build_no_store_error_checked(self.server, project);
            Err(Reply::error(&Owned(error).text().unwrap_or_default()))
        }
    }

    /// A second handle on `project`, for a tool that reads two projects.
    pub(crate) fn open_store(&self, project: &CStr) -> Option<Store<'a>> {
        // SAFETY: C reads the name and returns a handle this guard owns.
        let handle =
            unsafe { cbm_mcp_open_project_store(self.server, c_str(project)) };
        ptr::NonNull::new(handle).map(|handle| Store {
            handle,
            owned: true,
            server: PhantomData,
        })
    }

    pub(crate) fn cancelled(&self) -> bool {
        // SAFETY: C reads an atomic flag on the live server.
        unsafe { cbm_mcp_read_request_cancelled(self.server) }
    }
}

/// Run a handler for the C dispatcher. A panic becomes the reply `failed`.
///
/// # Safety
/// `server` must be the live server, and a non-null `arguments` a terminated
/// string, for the whole call.
pub(crate) unsafe fn serve(
    server: *mut c_void,
    arguments: *const c_char,
    failed: &CStr,
    handle: impl FnOnce(&Request<'_>) -> Reply,
) -> *mut c_char {
    let request = Request {
        server,
        // SAFETY: The caller lends the string for this call.
        arguments: unsafe { optional(arguments) }.unwrap_or(c"{}"),
    };
    panic::catch_unwind(AssertUnwindSafe(|| handle(&request)))
        .unwrap_or_else(|_| Reply::error(failed))
        .0
}

/// Lend `rows` to C as a pointer and an `int` count.
pub(crate) fn lend<T>(rows: &[T]) -> (*const T, c_int) {
    ffi_output::rows(rows);
    let count = c_int::try_from(rows.len()).expect("row count fits in int");
    (rows.as_ptr(), count)
}

type ResolveStore = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *mut *mut c_char,
) -> *mut c_void;

// Other modules declare the same C handles with their own opaque types.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_mcp_get_project_root(
        server: *mut c_void,
        project: *const c_char,
    ) -> *mut c_char;
    fn cbm_mcp_server_store(server: *mut c_void) -> *mut c_void;
    fn cbm_mcp_build_no_store_error_checked(
        server: *mut c_void,
        project: *const c_char,
    ) -> *mut c_char;
    fn cbm_mcp_resolve_read_store(
        server: *mut c_void,
        project: *const c_char,
        error: *mut *mut c_char,
    ) -> *mut c_void;
    fn cbm_mcp_result_from_json(
        arguments: *const c_char,
        json: *const c_char,
    ) -> *mut c_char;
    fn cbm_mcp_resolve_project_arg(arguments: *const c_char) -> *mut c_char;
    fn cbm_mcp_resolve_tool_store(
        server: *mut c_void,
        project: *const c_char,
        error: *mut *mut c_char,
    ) -> *mut c_void;
    fn cbm_mcp_open_project_store(
        server: *mut c_void,
        project: *const c_char,
    ) -> *mut c_void;
    fn cbm_mcp_read_request_cancelled(server: *mut c_void) -> bool;
    fn cbm_mcp_heap_strdup(text: *const c_char) -> *mut c_char;
    fn cbm_mcp_text_result(text: *const c_char, error: bool) -> *mut c_char;
    fn cbm_result_free(block: *mut c_void);
    fn cbm_store_close(store: *mut c_void);
}

#[path = "project_request.rs"]
pub(crate) mod project;

#[cfg(test)]
#[path = "request_test.rs"]
mod tests;
