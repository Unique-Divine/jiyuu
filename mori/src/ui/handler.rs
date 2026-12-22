//! Shared pieces for UI routes written in Rust: query parameters, project
//! stores and replies. Each matches what the C handlers in `src/ui` do.

use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_void};
use std::panic::{self, UnwindSafe};
use std::path::Path;
use std::ptr::NonNull;

use rusqlite::{Connection, Transaction, ffi};

use crate::ui_http_transport::Reply;

/// Longest project name in a query (the C handlers use `char project[256]`).
pub(super) const MAX_PROJECT_NAME: usize = 255;

unsafe extern "C" {
    fn cbm_validate_project_name(name: *const c_char) -> bool;
    fn cbm_store_open_path_query(path: *const c_char) -> *mut c_void;
    fn cbm_store_get_db(store: *mut c_void) -> *mut ffi::sqlite3;
    fn cbm_store_close(store: *mut c_void);
}

/// An error reply: the status and the text of `{"error":"..."}`. The text
/// goes into the body as is, so it must need no JSON escaping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HttpError(pub(super) c_int, pub(super) &'static str);

pub(super) const PROJECT_NOT_FOUND: HttpError =
    HttpError(404, "project not found");
pub(super) const CANNOT_OPEN_STORE: HttpError =
    HttpError(500, "cannot open store");

/// A status and the body that goes with it.
pub(super) type Answer = (c_int, Vec<u8>);

/// `message` as `{"error":"..."}`. It must need no JSON escaping.
pub(super) fn error_answer(status: c_int, message: &str) -> Answer {
    (status, format!(r#"{{"error":"{message}"}}"#).into_bytes())
}

/// The raw query string of a request, without the `?`.
#[derive(Clone, Copy)]
pub(super) struct Query<'a>(pub(super) &'a [u8]);

impl<'a> Query<'a> {
    /// Every raw value of `key`, in order. A key without `=` counts as empty.
    pub(super) fn raw_values(
        self,
        key: &'a [u8],
    ) -> impl Iterator<Item = &'a [u8]> {
        self.0.split(|&byte| byte == b'&').filter_map(move |pair| {
            let rest = pair.strip_prefix(key)?;
            if rest.is_empty() {
                return Some(b"".as_slice());
            }
            rest.strip_prefix(b"=")
        })
    }

    /// The decoded value of the first `key`, as `cbm_ui_http_query_param`
    /// reads it into a buffer of `max + 1` bytes. An empty, malformed or
    /// longer value is `None`, and later duplicates are not tried.
    ///
    /// A C handler that ignores the reader's result still sees the bytes
    /// decoded before a malformed `%`, so `path=src%zz` reads as `src` there.
    pub(super) fn text(self, key: &[u8], max: usize) -> Option<CString> {
        self.raw_values(key)
            .next()
            .and_then(|value| decode(value, max))
    }

    /// The first `key` for a C handler that ignores the reader's result: the
    /// bytes decoded before a malformed `%`, and empty text when the value is
    /// missing or longer than `max`.
    pub(super) fn lossy_text(self, key: &[u8], max: usize) -> CString {
        self.raw_values(key)
            .next()
            .and_then(|value| CString::new(decode_prefix(value, max).0).ok())
            .unwrap_or_default()
    }

    /// `text` read with `strtoll`, which accepts a decimal prefix and gives
    /// 0 when there is none. Cast to `i32` where the C handler used `atoi`.
    pub(super) fn number(self, key: &[u8], max: usize) -> Option<i64> {
        let value = self.text(key, max)?;
        // SAFETY: the value is NUL terminated and strtoll keeps no pointer.
        Some(unsafe { libc::strtoll(value.as_ptr(), std::ptr::null_mut(), 10) })
    }
}

fn hex(byte: u8) -> Option<u8> {
    (byte as char).to_digit(16).map(|value| value as u8)
}

/// Decode `+` and `%XX`. Rejects an empty result, a NUL byte and a value
/// over `max` bytes.
pub(super) fn decode(value: &[u8], max: usize) -> Option<CString> {
    let (decoded, complete) = decode_prefix(value, max);
    (complete && !decoded.is_empty())
        .then(|| CString::new(decoded).ok())
        .flatten()
}

/// The bytes before a malformed `%` or an encoded NUL, and whether they are
/// the whole value. Nothing of a value over `max` bytes is kept.
fn decode_prefix(mut value: &[u8], max: usize) -> (Vec<u8>, bool) {
    let mut decoded = Vec::new();
    while let [byte, rest @ ..] = value {
        let (byte, tail) = match (byte, rest) {
            (b'%', [high, low, tail @ ..]) => match (hex(*high), hex(*low)) {
                (Some(high), Some(low)) if (high, low) != (0, 0) => {
                    (high * 16 + low, tail)
                }
                _ => return (decoded, false),
            },
            (b'%', _) => return (decoded, false),
            (b'+', _) => (b' ', rest),
            _ => (*byte, rest),
        };
        if decoded.len() == max {
            return (Vec::new(), false);
        }
        decoded.push(byte);
        value = tail;
    }
    (decoded, true)
}

pub(super) fn valid_project(name: &CStr) -> bool {
    // SAFETY: the shared validator reads a NUL-terminated name.
    unsafe { cbm_validate_project_name(name.as_ptr()) }
}

/// A read-only store opened by the C query opener, so it takes the same WAL
/// first-access lock and reader settings as the C handlers.
pub(super) struct QueryStore(NonNull<c_void>);

impl QueryStore {
    pub(super) fn open(path: &Path) -> Option<Self> {
        let path = CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
        // SAFETY: the path is NUL terminated. The guard owns the store.
        NonNull::new(unsafe { cbm_store_open_path_query(path.as_ptr()) })
            .map(Self)
    }

    /// The open store, for C calls. It stays owned by this guard.
    pub(super) fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    /// Open `<cache>/<project>.db` with the replies of `atlas_open_project`.
    pub(super) fn open_project(
        cache: &Path,
        project: &CStr,
    ) -> Result<Self, HttpError> {
        let name = project.to_str().map_err(|_| PROJECT_NOT_FOUND)?;
        let path = cache.join(format!("{name}.db"));
        if !valid_project(project) || !path.exists() {
            return Err(PROJECT_NOT_FOUND);
        }
        Self::open(&path).ok_or(CANNOT_OPEN_STORE)
    }

    /// The C store, for C lookups that take it.
    pub(super) fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    /// Run `read` in one transaction on the store's connection.
    pub(super) fn snapshot<T>(
        &self,
        read: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        // SAFETY: this store outlives the transaction and the non-owning
        // Connection, which both drop before this returns.
        let db = unsafe { cbm_store_get_db(self.0.as_ptr()) };
        let mut connection = unsafe { Connection::from_handle(db) }?;
        let transaction = connection.transaction()?;
        let result = read(&transaction)?;
        transaction.commit()?;
        Ok(result)
    }
}

impl Drop for QueryStore {
    fn drop(&mut self) {
        // SAFETY: this guard owns the store, and snapshot returns no borrow.
        unsafe { cbm_store_close(self.0.as_ptr()) };
    }
}

/// The cache directory the C dispatcher passes to a route.
#[cfg(unix)]
pub(super) fn cache_path(cache: &CStr) -> Option<&Path> {
    use std::os::unix::ffi::OsStrExt;
    Some(Path::new(OsStr::from_bytes(cache.to_bytes())))
}

#[cfg(not(unix))]
pub(super) fn cache_path(cache: &CStr) -> Option<&Path> {
    cache.to_str().ok().map(|path| Path::new(OsStr::new(path)))
}

/// Where a route sends its one reply. The dispatcher picks `headers`, which
/// carry the content type: `cors_json` for JSON, `cors_html` for HTML.
pub(super) struct Responder {
    reply: Reply,
    context: *mut c_void,
    headers: *const c_char,
    deadline_ms: c_int,
}

impl Responder {
    /// # Safety
    ///
    /// `context` and `headers` must be the ones the dispatcher passed with
    /// `reply`, and must outlive this value.
    pub(super) unsafe fn new(
        reply: Reply,
        context: *mut c_void,
        headers: *const c_char,
        deadline_ms: c_int,
    ) -> Self {
        Self {
            reply,
            context,
            headers,
            deadline_ms,
        }
    }

    /// Send the handler's body with status 200, or its error as JSON. A panic
    /// must not reach C, so it becomes `on_panic`.
    pub(super) fn run(
        &self,
        on_panic: HttpError,
        handler: impl FnOnce() -> Result<Vec<u8>, HttpError> + UnwindSafe,
    ) {
        let error = |HttpError(status, message)| error_answer(status, message);
        self.answer(error(on_panic), || {
            handler().map_or_else(error, |body| (200, body))
        });
    }

    /// Send the status and body the handler picks, or `on_panic`.
    pub(super) fn answer(
        &self,
        on_panic: Answer,
        handler: impl FnOnce() -> Answer + UnwindSafe,
    ) {
        let (status, body) = panic::catch_unwind(handler).unwrap_or(on_panic);
        self.send(status, &body);
    }

    fn send(&self, status: c_int, body: &[u8]) {
        // SAFETY: new() requires a live reply context and headers. The
        // transport consumes the body before this returns.
        unsafe {
            (self.reply)(
                self.context,
                status,
                self.headers,
                body.as_ptr().cast(),
                body.len(),
                self.deadline_ms,
            )
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(query: &str, max: usize) -> Option<String> {
        Query(query.as_bytes())
            .text(b"key", max)
            .map(|value| value.into_string().unwrap())
    }

    #[test]
    fn query_text_matches_the_c_reader() {
        for (query, expected) in [
            ("key=a+b%2Fc%2f", Some("a b/c/")),
            ("other=1&key=x&key=y", Some("x")),
            ("keys=1&key=x", Some("x")),
            ("key=a=b", Some("a=b")),
            ("key=1234", Some("1234")),
            ("", None),
            ("key", None),
            ("key=", None),
            // The first match decides, even when a later one is usable.
            ("key&key=y", None),
            ("key=&key=y", None),
            ("key=%zz&key=y", None),
            ("key=%2", None),
            ("key=a%00b", None),
        ] {
            assert_eq!(text(query, 8).as_deref(), expected, "{query}");
        }
        assert_eq!(text("key=1234", 4).as_deref(), Some("1234"));
        assert_eq!(text("key=12345", 4), None);
        assert_eq!(text("key=%31%32%33%34", 4).as_deref(), Some("1234"));
    }

    #[test]
    fn lossy_text_keeps_what_the_c_reader_left_in_the_buffer() {
        for (query, expected) in [
            ("key=src%zz", "src"),
            ("key=src%2", "src"),
            ("key=src%00x", "src"),
            ("key=%zz&key=y", ""),
            ("key=12345678", "12345678"),
            ("key=123456789", ""),
            // A bad escape right after a full buffer comes before the length.
            ("key=12345678%zz", "12345678"),
            ("key&key=y", ""),
            ("", ""),
        ] {
            let text = Query(query.as_bytes()).lossy_text(b"key", 8);
            assert_eq!(text.to_str().unwrap(), expected, "{query}");
        }
    }

    #[test]
    fn query_number_reads_a_decimal_prefix() {
        for (query, expected) in [
            ("n=12", Some(12)),
            ("n=+-7x", Some(-7)),
            ("n=x", Some(0)),
            ("n=", None),
            ("n=12345678901", None),
        ] {
            let number = Query(query.as_bytes()).number(b"n", 10);
            assert_eq!(number, expected, "{query}");
        }
    }

    #[test]
    fn replies_carry_status_headers_and_deadline() {
        type Sent = Vec<(c_int, String, String, c_int)>;
        unsafe extern "C" fn record(
            context: *mut c_void,
            status: c_int,
            headers: *const c_char,
            body: *const c_void,
            len: usize,
            deadline_ms: c_int,
        ) {
            // SAFETY: the test passes a live Vec, C string and byte slice.
            let (sent, headers, body) = unsafe {
                (
                    &mut *context.cast::<Sent>(),
                    CStr::from_ptr(headers),
                    std::slice::from_raw_parts(body.cast::<u8>(), len),
                )
            };
            sent.push((
                status,
                headers.to_str().unwrap().into(),
                String::from_utf8(body.to_vec()).unwrap(),
                deadline_ms,
            ));
        }

        let mut sent = Sent::new();
        // SAFETY: the Vec and the header literal outlive the responder.
        let responder = unsafe {
            Responder::new(
                record,
                (&raw mut sent).cast(),
                c"X: 1\r\n".as_ptr(),
                7,
            )
        };
        let panicked = HttpError(500, "panicked");
        responder.run(panicked, || Ok(b"{}".to_vec()));
        responder.run(panicked, || Err(PROJECT_NOT_FOUND));
        responder.run(panicked, || panic!("handler bug"));
        let expected = [
            (200, "{}"),
            (404, r#"{"error":"project not found"}"#),
            (500, r#"{"error":"panicked"}"#),
        ]
        .map(|(status, body)| (status, "X: 1\r\n".into(), body.into(), 7));
        assert_eq!(sent, expected);
    }

    #[test]
    fn missing_and_invalid_projects_are_not_found() {
        let cache = std::env::temp_dir();
        for project in [c"no-such-mori-project", c"../escape", c"\xff"] {
            assert_eq!(
                QueryStore::open_project(&cache, project).err(),
                Some(PROJECT_NOT_FOUND)
            );
        }
    }
}
