//! Log, agent activity and settings routes of the graph UI, and the daemon
//! log lines that feed them.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, MutexGuard, PoisonError};

use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior,
};

use crate::decorator_tags::json::{Value, parse};
use crate::settings::ffi as settings;
use crate::ui_activity::{
    self as activity, IngestError, LogFilter, Origin, TailPaths, Unavailable,
    c_prefix, cut, field,
};
use crate::ui_config::{cache_dir, cache_or_temp_dir};
use crate::ui_handler::{
    Answer, MAX_PROJECT_NAME, Query, Responder, cache_path, error_answer,
};
use crate::ui_http_transport::{NativeRequest, Reply};

const RING_LINES: usize = 500;
const RING_LINE_MAX: usize = 511;
const BODY_MAX: usize = 64 * 1024;
const ENTRIES_MAX: usize = 100;
const FIELD_MAX: usize = 4096;
/// A record of this many bytes or more is dropped whole.
const RECORD_CAP: usize = 3 * 6 * FIELD_MAX + 4096;
const ROTATE_DEFAULT: u64 = 5 * 1024 * 1024;
const TAIL_DEFAULT: i32 = 200;
const TAIL_MAX: i32 = 1000;
/// Bytes read from the end of each old log file.
const IMPORT_MAX: u64 = 256 * 1024;
/// C held the journal path in `char[2048]` and the export path in
/// `char[1024]`; a longer one counts as unusable.
const JOURNAL_PATH_MAX: usize = 2047;
const EXPORT_PATH_MAX: usize = 1023;

const SETTINGS_HEADERS: &CStr =
    c"Content-Type: application/json\r\nCache-Control: no-store\r\n";
/// The callout for missed coverage links here. The UI security audit forbids
/// external URLs in the frontend source, so the backend supplies it.
const ISSUES_URL: &str = "https://github.com/Unique-Divine/jiyuu/issues/new";

unsafe extern "C" {
    fn cbm_mkdir_p(path: *const c_char, mode: c_int) -> bool;
    fn cbm_runtime_getenv(name: *const c_char) -> *const c_char;
}

/// The open journal and the newest daemon lines, which stand in for the
/// journal when it cannot be read.
struct Logs {
    journal: Option<(CString, Connection)>,
    ring: VecDeque<Vec<u8>>,
}

/// The daemon's log sink takes this lock on every line, so nothing that logs
/// through `cbm_log` may run under it.
static LOGS: Mutex<Logs> = Mutex::new(Logs {
    journal: None,
    ring: VecDeque::new(),
});

fn lock() -> MutexGuard<'static, Logs> {
    LOGS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn joined(directory: &CStr, name: &str, max: usize) -> Option<CString> {
    let path = [directory.to_bytes(), name.as_bytes()].concat();
    CString::new(path)
        .ok()
        .filter(|path| path.count_bytes() <= max)
}

impl Logs {
    fn remember(&mut self, line: &[u8]) {
        if self.ring.len() == RING_LINES {
            self.ring.pop_front();
        }
        self.ring.push_back(cut(line, RING_LINE_MAX).to_vec());
    }

    /// The journal of the current cache directory, opened on first use and
    /// after a failure. Only tests change the directory of a process.
    fn journal(&mut self) -> Result<(&CStr, &Connection), Unavailable> {
        let cache = cache_dir()
            .filter(|cache| !cache.is_empty())
            .ok_or(Unavailable)?;
        let path = joined(&cache, "/activity.db", JOURNAL_PATH_MAX)
            .ok_or(Unavailable)?;
        if self.journal.as_ref().is_none_or(|(open, _)| *open != path) {
            self.journal = None;
            // SAFETY: the directory is a C string. Open reports a missing one.
            unsafe { cbm_mkdir_p(cache.as_ptr(), 0o700) };
            let db = activity::open(cache_path(&path).ok_or(Unavailable)?)?;
            import_legacy(&db, &cache)?;
            self.journal = Some((path, db));
        }
        self.journal
            .as_ref()
            .map(|(path, db)| (path.as_c_str(), db))
            .ok_or(Unavailable)
    }
}

/// Import the end of an old `ui.log` once. Timestamps are kept and the
/// project stays unknown. The rows commit together with the marker, so a
/// restart cannot import them twice.
fn import_legacy(db: &Connection, cache: &CStr) -> Result<(), Unavailable> {
    let done = db
        .query_row(
            "SELECT 1 FROM activity_meta WHERE key='ui_legacy_import'",
            [],
            |_| Ok(()),
        )
        .optional()?;
    if done.is_some() {
        return Ok(());
    }
    let transaction =
        Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let mut partial = false;
    for name in ["/logs/ui.log.1", "/logs/ui.log"] {
        let path = joined(cache, name, JOURNAL_PATH_MAX).ok_or(Unavailable)?;
        let path = cache_path(&path).ok_or(Unavailable)?;
        let size = fs::metadata(path).map_or(0, |metadata| metadata.len());
        if size == 0 {
            continue;
        }
        let mut file = File::open(path).map_err(|_| Unavailable)?;
        let skipped = size.saturating_sub(IMPORT_MAX);
        let mut data = Vec::new();
        file.seek(SeekFrom::Start(skipped))
            .and_then(|_| file.take(IMPORT_MAX).read_to_end(&mut data))
            .map_err(|_| Unavailable)?;
        let mut rest = c_prefix(&data);
        let mut torn = skipped > 0;
        partial |= torn;
        while !rest.is_empty() {
            let Some(end) = rest.iter().position(|&byte| byte == b'\n') else {
                partial = true;
                break;
            };
            let line = &rest[..end];
            rest = &rest[end + 1..];
            // The read can start inside a line.
            if std::mem::take(&mut torn) {
                continue;
            }
            let record = parse(line);
            let is_text = |key| {
                let value = record.as_ref().and_then(|record| record.get(key));
                matches!(value, Some(Value::Str(_)))
            };
            if ["received", "page", "session"].into_iter().all(is_text) {
                activity::insert(&transaction, line, Origin::Import)?;
            } else {
                partial = true;
            }
        }
    }
    transaction.execute(
        "INSERT INTO activity_meta VALUES('ui_legacy_import',?1)",
        [if partial { "bounded" } else { "complete" }],
    )?;
    transaction.commit()?;
    Ok(())
}

/// Nothing to set up. C callers keep the call they had for its mutex.
#[unsafe(no_mangle)]
extern "C" fn cbm_ui_log_init() {}

/// The daemon's log sink: store a line in the journal and in memory.
///
/// # Safety
/// `line` is NULL or a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_ui_log_append(line: *const c_char) {
    if line.is_null() {
        return;
    }
    // SAFETY: the caller supplies a C string.
    let line = unsafe { CStr::from_ptr(line) }.to_bytes();
    // A panic must not reach the C logger, which has nowhere to report it.
    let _ = catch_unwind(|| {
        let mut logs = lock();
        if let Ok((_, db)) = logs.journal() {
            let _ = activity::insert(db, line, Origin::Daemon);
        }
        logs.remember(line);
    });
}

/// Close the journal. A later line opens it again.
#[unsafe(no_mangle)]
extern "C" fn cbm_ui_log_close() {
    let _ = catch_unwind(|| lock().journal = None);
}

/// The memory ring as the reply C built without a journal. Only `"`, `\` and
/// newlines are escaped.
fn ring_reply(ring: &VecDeque<Vec<u8>>, count: usize) -> Vec<u8> {
    let mut out = b"{\"lines\":[".to_vec();
    let skip = ring.len().saturating_sub(count);
    for (index, line) in ring.iter().skip(skip).enumerate() {
        out.extend_from_slice(if index > 0 { b",\"" } else { b"\"" });
        for &byte in line {
            match byte {
                b'"' | b'\\' => out.extend([b'\\', byte]),
                b'\n' => out.extend(*b"\\n"),
                _ => out.push(byte),
            }
        }
        out.push(b'"');
    }
    let total = ring.len();
    out.extend(format!("],\"persistent\":false,\"total\":{total}}}").bytes());
    out
}

fn get_logs(query: Query<'_>) -> Answer {
    let limit = query
        .number(b"lines", 15)
        .map(|lines| lines as i32)
        .filter(|lines| (1..=RING_LINES as i32).contains(lines))
        .unwrap_or(100);
    let severity = query
        .text(b"min_level", 15)
        .or_else(|| query.text(b"level", 15));
    let min_level = match severity.as_deref().map(CStr::to_bytes) {
        Some(b"error") => 3,
        Some(b"warn") => activity::WARN,
        Some(b"info") => 1,
        _ => 0,
    };
    let text = query.text(b"q", 256);
    let project = query.text(b"project", MAX_PROJECT_NAME);
    let scope = query.text(b"scope", 31);
    let unattributed = scope.as_deref() == Some(c"unattributed");
    let unusable = |key: &'static [u8], value: &Option<CString>| {
        value.is_none() && query.raw_values(key).next().is_some()
    };
    if unusable(b"q", &text)
        || unusable(b"project", &project)
        || unusable(b"scope", &scope)
        || scope
            .as_deref()
            .is_some_and(|scope| scope != c"daemon" && scope != c"unattributed")
        || (project.is_some() && scope.is_some())
    {
        return error_answer(
            400,
            "choose an exact project or unattributed scope",
        );
    }
    let filter = LogFilter {
        after: query.number(b"after", 31).unwrap_or(-1),
        limit,
        min_level,
        project: project.as_deref().map(CStr::to_bytes),
        unattributed,
        query: text.as_deref().unwrap_or_default().to_bytes(),
    };
    let mut logs = lock();
    let page = logs
        .journal()
        .and_then(|(_, db)| activity::logs(db, &filter));
    if let Ok(page) = page {
        return (200, page);
    }
    // Lines in memory have no reliable project, so they never answer a
    // filtered request.
    if project.is_some() || unattributed || text.is_some() || min_level > 0 {
        let body =
            r#"{"error":"scoped log storage unavailable","persistent":false}"#;
        return (503, body.into());
    }
    (200, ring_reply(&logs.ring, limit as usize))
}

fn agent_events(request: &NativeRequest) -> Answer {
    let mut logs = lock();
    let journal = logs.journal();
    let reply = if request.is_post() {
        journal
            .map_err(|_| IngestError::Unavailable)
            .and_then(|(_, db)| activity::ingest(db, c_prefix(request.body())))
    } else {
        let query = Query(request.query());
        let project = query.lossy_text(b"project", MAX_PROJECT_NAME);
        // SAFETY: both values are C strings, and strtoll keeps no pointer.
        let number = |key, max| unsafe {
            let value = query.lossy_text(key, max);
            libc::strtoll(value.as_ptr(), std::ptr::null_mut(), 10)
        };
        let (after, limit) = (number(b"after", 31), number(b"limit", 15));
        journal
            .and_then(|(_, db)| {
                activity::agents(db, project.to_bytes(), after, limit as i32)
            })
            .map_err(|_| IngestError::Unavailable)
    };
    match reply {
        Ok(json) => (200, json),
        Err(IngestError::Invalid) => error_answer(400, "invalid event batch"),
        Err(IngestError::Unavailable) => {
            error_answer(503, "activity storage unavailable")
        }
    }
}

/// The JSONL copy of accepted frontend entries, for local `tail` use.
fn export_path() -> Option<CString> {
    let directory = cache_or_temp_dir();
    joined(&directory, "/logs/ui.log", EXPORT_PATH_MAX)
}

fn rotate_bytes() -> u64 {
    // SAFETY: the name is a C string. The result is NULL or a C string that
    // strtoll reads before this returns.
    let configured = unsafe {
        let value = cbm_runtime_getenv(c"CBM_UI_LOG_ROTATE_BYTES".as_ptr());
        if value.is_null() {
            0
        } else {
            libc::strtoll(value, std::ptr::null_mut(), 10)
        }
    };
    u64::try_from(configured)
        .ok()
        .filter(|&bytes| bytes > 0)
        .unwrap_or(ROTATE_DEFAULT)
}

/// Append accepted records to the export, first moving a full file aside.
struct Export(Option<File>);

impl Export {
    fn open(path: &CStr) -> Self {
        let Some(file) = cache_path(path) else {
            return Self(None);
        };
        if fs::metadata(file).is_ok_and(|data| data.len() >= rotate_bytes()) {
            let mut previous = file.as_os_str().to_owned();
            previous.push(".1");
            let _ = fs::rename(file, previous);
        }
        let append =
            || OpenOptions::new().append(true).create(true).open(file).ok();
        Self(append().or_else(|| {
            let bytes = path.to_bytes();
            let end = bytes.iter().rposition(|&byte| byte == b'/')?;
            let parent = CString::new(&bytes[..end]).ok()?;
            // SAFETY: the directory is a C string. The next open reports a
            // missing one.
            unsafe { cbm_mkdir_p(parent.as_ptr(), 0o755) };
            append()
        }))
    }

    fn write(self, records: &[u8]) -> bool {
        self.0
            .is_some_and(|mut file| file.write_all(records).is_ok())
    }
}

/// Escape text the way `cbm_json_escape` does: other control characters
/// become `\u00xx` in lowercase.
fn push_escaped(out: &mut Vec<u8>, text: &[u8]) {
    for &byte in text {
        match byte {
            b'"' | b'\\' => out.extend([b'\\', byte]),
            b'\n' => out.extend(*b"\\n"),
            b'\r' => out.extend(*b"\\r"),
            b'\t' => out.extend(*b"\\t"),
            0..0x20 => out.extend(format!("\\u{byte:04x}").bytes()),
            _ => out.push(byte),
        }
    }
}

/// Append `"key":"text"`, cut to `cap` bytes at a character boundary with a
/// note that says so.
fn push_text(out: &mut Vec<u8>, key: &str, text: &[u8], cap: usize) {
    out.extend(format!("\"{key}\":\"").bytes());
    if text.len() > cap {
        let end = (0..=cap)
            .rev()
            .find(|&end| text[end] & 0xC0 != 0x80)
            .unwrap_or(0);
        push_escaped(out, &text[..end]);
        out.extend(format!(" [cut at {cap}]").bytes());
    } else {
        push_escaped(out, text);
    }
    out.push(b'"');
}

fn level_name(entry: &Value) -> &'static str {
    let level = field(Some(entry), "level");
    ["debug", "log", "info", "warn", "error"]
        .into_iter()
        .find(|name| name.as_bytes() == level)
        .unwrap_or("log")
}

/// One entry of a post as its journal line. `head` holds the members every
/// entry of the post shares.
fn record(head: &[u8], entry: &Value, post: &Value) -> Vec<u8> {
    let mut out = head.to_vec();
    let number = |out: &mut Vec<u8>, key: &str| {
        let value = match entry.get(key) {
            Some(Value::Real(_)) => 0,
            Some(value) => match value.integer() {
                Some(value) => value,
                None => return,
            },
            None => return,
        };
        out.extend(format!(",\"{key}\":{value}").bytes());
    };
    let string = |out: &mut Vec<u8>, key: &str, value: Option<&Value>| {
        if let Some(text) = value.and_then(Value::as_str) {
            out.push(b',');
            push_text(out, key, c_prefix(text.as_bytes()), FIELD_MAX);
        }
    };
    number(&mut out, "seq");
    string(&mut out, "ts", entry.get("ts"));
    out.extend(format!(",\"level\":\"{}\"", level_name(entry)).bytes());
    for key in ["source", "message"] {
        out.push(b',');
        push_text(&mut out, key, field(Some(entry), key), FIELD_MAX);
    }
    for key in ["detail", "stack", "url"] {
        string(&mut out, key, entry.get(key));
    }
    number(&mut out, "line");
    number(&mut out, "col");
    // The entry names its owner at the time of the event, before a later
    // flush can cross a project switch. An explicit null means unknown.
    let project = entry.get("project").or_else(|| post.get("project"));
    let usable = |text: &str| (1..=MAX_PROJECT_NAME).contains(&text.len());
    if project.and_then(Value::as_str).is_some_and(usable) {
        string(&mut out, "project", project);
    }
    out.extend(*b"}\n");
    out
}

/// Store the frontend's log entries. A failed journal write is a 503 the
/// frontend can retry; the session and sequence number make that safe.
fn post_ui_log(body: &[u8]) -> Answer {
    if body.len() > BODY_MAX {
        return error_answer(413, &format!("body exceeds {BODY_MAX} bytes"));
    }
    if body.is_empty() {
        return error_answer(400, "invalid body");
    }
    let Some(post) = parse(body) else {
        return error_answer(400, "invalid json");
    };
    let Some(Value::Array(entries)) = post.get("entries") else {
        return error_answer(400, "entries[] required");
    };
    let Some(path) = export_path() else {
        return error_answer(500, "no log path");
    };
    let mut logs = lock();
    let journal = logs.journal().and_then(|(_, db)| {
        let now = "SELECT strftime('%Y-%m-%dT%H:%M:%SZ','now')";
        Ok((db, db.query_row(now, [], |row| row.get::<_, String>(0))?))
    });
    let Ok((db, received)) = journal else {
        return error_answer(503, "activity storage unavailable");
    };
    let mut head = format!("{{\"received\":\"{received}\",").into_bytes();
    push_text(&mut head, "page", field(Some(&post), "page"), 256);
    head.push(b',');
    push_text(&mut head, "session", field(Some(&post), "session"), 128);

    let export = Export::open(&path);
    let mut records = Vec::new();
    let mut lines = Vec::new();
    let (mut accepted, mut duplicates, mut dropped) = (0, 0, 0);
    let mut storage_error = false;
    for entry in entries {
        let line = Some(entry)
            .filter(|entry| matches!(entry, Value::Object(_)))
            .filter(|_| accepted + duplicates < ENTRIES_MAX)
            .map(|entry| record(&head, entry, &post))
            .filter(|line| line.len() < RECORD_CAP);
        let Some(line) = line else {
            dropped += 1;
            continue;
        };
        match activity::insert(db, &line, Origin::Frontend) {
            Err(Unavailable) => {
                storage_error = true;
                break;
            }
            Ok(false) => duplicates += 1,
            Ok(true) => {
                accepted += 1;
                records.extend_from_slice(&line);
                lines.push(activity::frontend_line(
                    level_name(entry),
                    field(Some(entry), "source"),
                    field(Some(entry), "message"),
                ));
            }
        }
    }
    let file_error = !export.write(&records);
    for line in &lines {
        logs.remember(line);
    }
    drop(logs);

    let mut reply = format!(
        "{{\"accepted\":{accepted},\"dropped\":{dropped},\"duplicates\":{duplicates},\"path\":\""
    )
    .into_bytes();
    push_escaped(&mut reply, path.to_bytes());
    reply.extend(
        format!(
            "\",\"persistent\":true,\"storage_error\":{storage_error},\"file_error\":{file_error}}}"
        )
        .bytes(),
    );
    (if storage_error { 503 } else { 200 }, reply)
}

/// The newest frontend entries, read from the journal.
fn get_ui_log(query: Query<'_>) -> Answer {
    let lines = query
        .number(b"lines", 15)
        .map(|lines| lines as i32)
        .filter(|lines| (1..=TAIL_MAX).contains(lines))
        .unwrap_or(TAIL_DEFAULT);
    let Some(path) = export_path() else {
        return error_answer(500, "no log path");
    };
    let previous = joined(&path, ".1", usize::MAX)
        .filter(|path| cache_path(path).is_some_and(|path| path.exists()));
    let mut logs = lock();
    let tail = logs.journal().and_then(|(journal, db)| {
        let paths = TailPaths {
            journal: journal.to_bytes(),
            export: path.to_bytes(),
            previous: previous.as_deref().map(CStr::to_bytes),
        };
        activity::ui_tail(db, lines, &paths)
    });
    match tail {
        Ok(json) => (200, json),
        Err(Unavailable) => error_answer(503, "activity storage unavailable"),
    }
}

/// The interface language and build facts the frontend starts with.
fn ui_config(accept_language: &[u8], version: &str) -> Answer {
    let pinned =
        settings::open_default_store().and_then(|store| store.get(b"ui-lang"));
    let lang = match pinned.as_deref() {
        Some(b"zh") => "zh",
        Some(b"en") => "en",
        _ if accept_language.windows(2).any(|pair| pair == b"zh") => "zh",
        _ => "en",
    };
    let body = format!(
        "{{\"lang\":\"{lang}\",\"version\":\"{version}\",\"upstream_issues_url\":\"{ISSUES_URL}\"}}"
    );
    (200, body.into())
}

fn runtime_config(request: &NativeRequest) -> Answer {
    let cache = cache_dir();
    let (status, json) = if request.is_post() {
        settings::apply_json(cache.as_deref(), Some(request.body()))
    } else {
        (200, settings::get_json(cache.as_deref()))
    };
    match json {
        Some(json) => (c_int::from(status), json.into_bytes()),
        None => error_answer(500, "Configuration storage unavailable."),
    }
}

/// Run a handler for the C dispatcher.
///
/// # Safety
/// `request` and the reply context are live until this returns, and `headers`
/// is a C string that is.
unsafe fn serve(
    request: *const NativeRequest,
    reply: Reply,
    context: *mut c_void,
    headers: *const c_char,
    deadline_ms: c_int,
    handler: impl FnOnce(&NativeRequest) -> Answer,
) {
    // SAFETY: the caller upholds the contract of Responder::new and supplies
    // a live request.
    let (responder, request) = unsafe {
        (
            Responder::new(reply, context, headers, deadline_ms),
            &*request,
        )
    };
    let on_panic = error_answer(500, "request failed");
    responder.answer(on_panic, AssertUnwindSafe(|| handler(request)));
}

/// # Safety
/// The dispatcher supplies the pointers `serve` requires.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_ui_logs_reply(
    request: *const NativeRequest,
    reply: Reply,
    context: *mut c_void,
    headers: *const c_char,
    deadline_ms: c_int,
) {
    // SAFETY: the dispatcher upholds the contract of serve.
    unsafe {
        serve(request, reply, context, headers, deadline_ms, |request| {
            get_logs(Query(request.query()))
        });
    }
}

/// # Safety
/// The dispatcher supplies the pointers `serve` requires.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_ui_agent_events_reply(
    request: *const NativeRequest,
    reply: Reply,
    context: *mut c_void,
    headers: *const c_char,
    deadline_ms: c_int,
) {
    // SAFETY: the dispatcher upholds the contract of serve.
    unsafe {
        serve(request, reply, context, headers, deadline_ms, agent_events);
    }
}

/// # Safety
/// The dispatcher supplies the pointers `serve` requires.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_ui_log_reply(
    request: *const NativeRequest,
    reply: Reply,
    context: *mut c_void,
    headers: *const c_char,
    deadline_ms: c_int,
) {
    // SAFETY: the dispatcher upholds the contract of serve.
    unsafe {
        serve(request, reply, context, headers, deadline_ms, |request| {
            if request.is_post() {
                post_ui_log(request.body())
            } else {
                get_ui_log(Query(request.query()))
            }
        });
    }
}

/// # Safety
/// The dispatcher supplies the pointers `serve` requires, and `version` is a
/// C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_ui_config_reply(
    version: *const c_char,
    request: *const NativeRequest,
    reply: Reply,
    context: *mut c_void,
    headers: *const c_char,
    deadline_ms: c_int,
) {
    // SAFETY: the dispatcher upholds the contract of serve, and the version
    // is a string literal.
    unsafe {
        let version = CStr::from_ptr(version).to_string_lossy();
        serve(request, reply, context, headers, deadline_ms, |request| {
            ui_config(request.accept_language(), &version)
        });
    }
}

/// # Safety
/// The dispatcher supplies the pointers `serve` requires.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_ui_runtime_config_reply(
    port: c_int,
    request: *const NativeRequest,
    reply: Reply,
    context: *mut c_void,
    deadline_ms: c_int,
) {
    settings::note_http_port(port);
    let headers = SETTINGS_HEADERS.as_ptr();
    // SAFETY: the dispatcher upholds the contract of serve, and the headers
    // are static.
    unsafe {
        serve(
            request,
            reply,
            context,
            headers,
            deadline_ms,
            runtime_config,
        );
    }
}
