//! Key-value config store on `_config.db`, and the `mori config` key table.

use std::ffi::{CStr, OsString, c_int, c_long, c_void};
use std::path::Path;
use std::ptr;

use rusqlite::types::{ToSql, ToSqlOutput, ValueRef};
use rusqlite::{Connection, OpenFlags, ffi};

use super::log::{self, Level};

pub(crate) const DB_FILENAME: &str = "_config.db";

pub(crate) const AUTO_INDEX: &CStr = c"auto_index";
pub(crate) const AUTO_INDEX_LIMIT: &CStr = c"auto_index_limit";
pub(crate) const AUTO_WATCH: &CStr = c"auto_watch";
pub(crate) const IGNORE_WORKTREES: &CStr = c"ignore_worktrees";
pub(crate) const DOC_CANDIDATES: &CStr = c"doc_candidates";
pub(crate) const INSTALL_HOOKS: &CStr = c"install_hooks";
pub(crate) const UI_LANG: &CStr = c"ui-lang";
pub(crate) const WATCHER_ENABLED: &CStr = c"watcher_enabled";
pub(crate) const WATCH_NON_GIT: &CStr = c"watch_non_git";
/// Stored with the UI settings, not in the `config` table.
pub(crate) const UI_ENABLED: &CStr = c"ui_enabled";
pub(crate) const UI_PORT: &CStr = c"ui_port";

/// One `mori config` key.
pub(crate) struct Key {
    pub(crate) name: &'static CStr,
    pub(crate) default: &'static CStr,
    pub(crate) help: &'static CStr,
}

const fn key(
    name: &'static CStr,
    default: &'static CStr,
    help: &'static CStr,
) -> Key {
    Key {
        name,
        default,
        help,
    }
}

/// list, get, help and key validation all read this table. The defaults
/// mirror the fallbacks of the runtime readers; keep them in sync.
pub(crate) static KEYS: [Key; 15] = [
    key(
        AUTO_INDEX,
        c"false",
        c"Enable auto-indexing on MCP session start",
    ),
    key(
        AUTO_INDEX_LIMIT,
        c"50000",
        c"Max files for auto-indexing new projects",
    ),
    key(
        AUTO_WATCH,
        c"true",
        c"Register background git watcher on session connect",
    ),
    key(
        IGNORE_WORKTREES,
        c"false",
        c"Skip linked git worktrees when indexing automatically",
    ),
    // Unset: the index mode decides.
    key(
        DOC_CANDIDATES,
        c"auto",
        c"Doc-code candidates: auto = on for full, off for moderate/fast; true/false forces",
    ),
    key(
        WATCHER_ENABLED,
        c"true",
        c"Run the background watcher thread (auto-reindex); false to disable",
    ),
    key(
        WATCH_NON_GIT,
        c"false",
        c"Also poll non-git project roots for changes (file-tree scan); off by default",
    ),
    key(INSTALL_HOOKS, c"true", c"Install managed client hooks"),
    key(UI_LANG, c"auto", c"Pin graph UI language: en, zh, or auto"),
    key(
        UI_ENABLED,
        c"false",
        c"Serve the graph UI on a loopback HTTP port",
    ),
    key(
        UI_PORT,
        c"9749",
        c"Port for the graph UI listener when enabled",
    ),
    key(
        c"index_max_files",
        c"off",
        c"Max accepted source files per index, or off",
    ),
    key(
        c"index_max_source_mb",
        c"off",
        c"Max accepted source MiB per index, or off",
    ),
    key(
        c"index_max_rss_mb",
        c"off",
        c"Max worker process-tree charged memory MiB, or off",
    ),
    key(
        c"index_max_duration_seconds",
        c"off",
        c"Max wall-clock seconds for the whole index request, or off",
    ),
];

/// Binds bytes as SQLite text, as C does with a `char *`.
pub(super) struct Text<'a>(pub(super) &'a [u8]);

impl ToSql for Text<'_> {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(ValueRef::Text(self.0)))
    }
}

/// `sqlite3_column_text` read as a C string: the bytes before the first NUL,
/// or `None` for SQL NULL.
pub(super) fn column_text(value: ValueRef<'_>) -> Option<Vec<u8>> {
    let mut text = match value {
        ValueRef::Null => return None,
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => bytes.to_vec(),
        ValueRef::Integer(number) => number.to_string().into_bytes(),
        ValueRef::Real(number) => number.to_string().into_bytes(),
    };
    if let Some(nul) = text.iter().position(|&byte| byte == 0) {
        text.truncate(nul);
    }
    Some(text)
}

/// C `strtoll(text, &end, 10)` bounded to `min..=max`: the value (saturated
/// on overflow), the index where parsing stopped (0 without digits), and
/// whether the value overflowed (ERANGE).
pub(super) fn strtoll(text: &[u8], min: i64, max: i64) -> (i64, usize, bool) {
    let mut index = text
        .iter()
        .position(|byte| !matches!(byte, b' ' | b'\t'..=b'\r'))
        .unwrap_or(text.len());
    let negative = text.get(index) == Some(&b'-');
    if matches!(text.get(index), Some(b'-' | b'+')) {
        index += 1;
    }
    let digits = index;
    let mut value: i64 = 0;
    let mut overflow = false;
    while let Some(digit) = text.get(index).filter(|byte| byte.is_ascii_digit())
    {
        let digit = i64::from(digit - b'0');
        let next = value.checked_mul(10).and_then(|value| {
            if negative {
                value.checked_sub(digit)
            } else {
                value.checked_add(digit)
            }
        });
        match next.filter(|next| (min..=max).contains(next)) {
            Some(next) if !overflow => value = next,
            _ => {
                overflow = true;
                value = if negative { min } else { max };
            }
        }
        index += 1;
    }
    if index == digits {
        return (0, 0, false);
    }
    (value, index, overflow)
}

/// C `strtol` for a string that must be a whole base-10 integer.
// A C long is 32 bits on Windows.
#[allow(clippy::unnecessary_cast)]
pub(crate) fn strtol(text: &[u8]) -> Option<c_long> {
    let (value, end, _) = strtoll(text, c_long::MIN as i64, c_long::MAX as i64);
    (end != 0 && end == text.len()).then_some(value as c_long)
}

// A commit holds _config.db's lock for milliseconds, so its release is an
// event that always comes; waiting for it is not a race. Failing on the lock
// instead (SQLite's default) let one process's routine commit fail another.
// The bound only catches a wedged holder. Each busy wait is logged once
// (SQLite restarts the attempt count for every lock attempt), so a test that
// holds the lock can observe the waiter instead of guessing a duration.
const BUSY_TIMEOUT_MS: i64 = 3000;
const BUSY_STEP_MS: c_int = 10;

extern "C" fn busy_wait(_context: *mut c_void, attempts: c_int) -> c_int {
    if attempts == 0 {
        log::event(
            Level::Warn,
            c"config_db.busy_wait",
            (c"action", c"waiting for a settings writer"),
            None,
        );
    }
    if i64::from(attempts) * i64::from(BUSY_STEP_MS) >= BUSY_TIMEOUT_MS {
        return 0;
    }
    // SAFETY: sqlite3_sleep takes no pointers.
    unsafe { ffi::sqlite3_sleep(BUSY_STEP_MS) };
    1
}

/// Every connection to `_config.db` waits for a committing writer instead of
/// failing on its lock.
pub(super) fn wait_for_writers(db: &Connection) {
    // SAFETY: the handle belongs to this open connection, and the handler
    // is a static function that uses no context.
    unsafe {
        ffi::sqlite3_busy_handler(db.handle(), Some(busy_wait), ptr::null_mut());
    }
}

/// `<cache_dir>/_config.db`, joined as C does (`"%s/_config.db"`).
pub(super) fn db_path(cache_dir: &Path) -> OsString {
    let mut path = cache_dir.as_os_str().to_owned();
    path.push("/");
    path.push(DB_FILENAME);
    path
}

/// Persistent key-value settings in the `config` table of `_config.db`.
pub(crate) struct ConfigStore {
    db: Connection,
}

impl ConfigStore {
    /// Opens (and creates) `_config.db` in an existing cache directory.
    pub(crate) fn open(cache_dir: &Path) -> Option<Self> {
        // The flags of sqlite3_open.
        let db = Connection::open_with_flags(
            db_path(cache_dir),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )
        .ok()?;
        // Another process mid-commit is waited out; failing here failed every
        // settings write behind it, the daemon's UI save included.
        wait_for_writers(&db);
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS config (key TEXT PRIMARY KEY, value TEXT)",
        )
        .ok()?;
        Some(Self { db })
    }

    pub(super) fn into_connection(self) -> Connection {
        self.db
    }

    /// The stored value, cut to what `cbm_config_get`'s 4 KiB buffer held.
    pub(crate) fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        const RESULT_CAP: usize = 4096;
        let mut statement = self
            .db
            .prepare("SELECT value FROM config WHERE key = ?")
            .ok()?;
        let mut rows = statement.query([Text(key)]).ok()?;
        let row = rows.next().ok()??;
        let mut value = column_text(row.get_ref(0).ok()?)?;
        value.truncate(RESULT_CAP - 1);
        Some(value)
    }

    /// A key set to a boolean (`true`/`1`/`on`, `false`/`0`/`off`). Unset
    /// or unparseable is `None`, and the caller's own default applies.
    pub(crate) fn get_bool_set(&self, key: &[u8]) -> Option<bool> {
        match self.get(key)?.as_slice() {
            b"true" | b"1" | b"on" => Some(true),
            b"false" | b"0" | b"off" => Some(false),
            _ => None,
        }
    }

    pub(crate) fn get_bool(&self, key: &[u8], default: bool) -> bool {
        self.get_bool_set(key).unwrap_or(default)
    }

    /// The value as a C `int`; `default` when unset or not a whole number.
    pub(crate) fn get_int(&self, key: &[u8], default: c_int) -> c_int {
        self.get(key)
            .and_then(|value| strtol(&value))
            // C casts the long to int.
            .map_or(default, |value| value as c_int)
    }

    pub(crate) fn set(&self, key: &[u8], value: &[u8]) -> rusqlite::Result<()> {
        self.db
            .execute(
                "INSERT OR REPLACE INTO config (key, value) VALUES (?, ?)",
                [Text(key), Text(value)],
            )
            .map(drop)
    }

    pub(crate) fn delete(&self, key: &[u8]) -> rusqlite::Result<()> {
        self.db
            .execute("DELETE FROM config WHERE key = ?", [Text(key)])
            .map(drop)
    }
}

/// Whether the background watcher runs (default true). A store that failed
/// to open must never silently disable the watcher.
pub(crate) fn watcher_enabled(store: Option<&ConfigStore>) -> bool {
    store.is_none_or(|store| store.get_bool(WATCHER_ENABLED.to_bytes(), true))
}

/// Opt-in tree polling of non-git roots (default false).
pub(crate) fn watch_non_git(store: Option<&ConfigStore>) -> bool {
    store.is_some_and(|store| store.get_bool(WATCH_NON_GIT.to_bytes(), false))
}

#[cfg(test)]
#[path = "store_test.rs"]
mod tests;
