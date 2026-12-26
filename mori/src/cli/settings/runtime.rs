//! Typed, local configuration. SQLite batches are atomic; environment
//! overrides are loaded once per process and never exported to child
//! environments.

use std::ffi::{CStr, CString, OsString, c_long};
use std::fmt;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, ffi};
use serde::Serialize;
use serde::de::{
    Deserialize, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor,
};

use super::log::{self, Level};
use super::store::{
    ConfigStore, Text, column_text, db_path, strtol, strtoll, wait_for_writers,
};

const VALUE_CAP: usize = 256;
const PATH_CAP: usize = 4096;
const BODY_CAP: usize = 32768;
const INT_MAX: f64 = i32::MAX as f64;
/// The largest C `long` that a JSON number carries exactly.
const MAX_LONG: f64 = if (c_long::MAX as f64) < 9007199254740991.0 {
    c_long::MAX as f64
} else {
    9007199254740991.0
};
const LOG_LEVELS: [&str; 5] = ["debug", "info", "warn", "error", "none"];

#[derive(Clone, Copy, PartialEq)]
enum Storage {
    Env,
    Config,
    Ui,
    Reference,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Boolean,
    Integer,
    Number,
    Enum,
    String,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Boolean => "boolean",
            Kind::Integer => "integer",
            Kind::Number => "number",
            Kind::Enum => "enum",
            Kind::String => "string",
        }
    }
}

struct Setting {
    key: &'static str,
    label: &'static str,
    description: &'static str,
    category: &'static str,
    kind: Kind,
    default: Option<&'static str>,
    minimum: f64,
    maximum: f64,
    options: Option<&'static str>,
    source_file: &'static str,
    apply_mode: &'static str,
    storage: Storage,
}

#[allow(clippy::too_many_arguments)]
const fn env(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    category: &'static str,
    kind: Kind,
    default: Option<&'static str>,
    minimum: f64,
    maximum: f64,
    options: Option<&'static str>,
    source_file: &'static str,
) -> Setting {
    Setting {
        key,
        label,
        description,
        category,
        kind,
        default,
        minimum,
        maximum,
        options,
        source_file,
        apply_mode: "restart",
        storage: Storage::Env,
    }
}

#[allow(clippy::too_many_arguments)]
const fn config(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    kind: Kind,
    default: Option<&'static str>,
    minimum: f64,
    maximum: f64,
    source_file: &'static str,
    apply_mode: &'static str,
) -> Setting {
    Setting {
        key,
        label,
        description,
        category: "Indexing",
        kind,
        default,
        minimum,
        maximum,
        options: None,
        source_file,
        apply_mode,
        storage: Storage::Config,
    }
}

#[allow(clippy::too_many_arguments)]
const fn server(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    kind: Kind,
    default: &'static str,
    minimum: f64,
    maximum: f64,
    options: Option<&'static str>,
    source_file: &'static str,
    apply_mode: &'static str,
    storage: Storage,
) -> Setting {
    Setting {
        key,
        label,
        description,
        category: "Server",
        kind,
        default: Some(default),
        minimum,
        maximum,
        options,
        source_file,
        apply_mode,
        storage,
    }
}

const fn reference(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    source_file: &'static str,
) -> Setting {
    Setting {
        key,
        label,
        description,
        category: "Reference",
        kind: Kind::String,
        default: None,
        minimum: 0.0,
        maximum: 0.0,
        options: None,
        source_file,
        apply_mode: "launch",
        storage: Storage::Reference,
    }
}

use Kind::{Boolean, Enum, Integer, Number};

const SETTINGS: [Setting; 49] = [
    config(
        "auto_index",
        "Automatic indexing",
        "Index a project when an MCP session connects.",
        Boolean,
        Some("false"),
        0.0,
        0.0,
        "src/daemon/application/jobs.rs",
        "next-session",
    ),
    config(
        "auto_index_limit",
        "Automatic indexing file limit",
        "Maximum discovered files for automatic indexing of a new project.",
        Integer,
        Some("50000"),
        1.0,
        INT_MAX,
        "src/mcp/server/session.rs",
        "next-session",
    ),
    config(
        "auto_watch",
        "Automatic watching",
        "Register a background Git watcher when an MCP session connects.",
        Boolean,
        Some("true"),
        0.0,
        0.0,
        "src/daemon/application/jobs.rs",
        "next-session",
    ),
    // No fixed default: unset, the index mode decides (shown as automatic).
    config(
        "doc_candidates",
        "Doc-code candidates",
        "Score documentation sections against code for doc-code candidates. Automatic: on for full indexes, off for moderate and fast; on or off applies to every mode. Costly on very large repositories; off stores none.",
        Boolean,
        None,
        0.0,
        0.0,
        "src/mcp/index_repository/native.rs",
        "next-session",
    ),
    config(
        "watcher_enabled",
        "Background watcher",
        "Enable the daemon's background watcher thread.",
        Boolean,
        Some("true"),
        0.0,
        0.0,
        "src/daemon/application/watches.rs",
        "restart",
    ),
    server(
        "ui-lang",
        "Interface language",
        "Language preference used by subsequent HTTP requests.",
        Enum,
        "auto",
        0.0,
        0.0,
        Some("auto|en|zh"),
        "src/ui/logs.rs",
        "next-request",
        Storage::Config,
    ),
    server(
        "ui_enabled",
        "HTTP interface",
        "Enable the loopback HTTP interface. Without a legacy config file, a build with embedded assets enables it automatically.",
        Boolean,
        "false",
        0.0,
        0.0,
        None,
        "src/ui/config.rs",
        "restart",
        Storage::Ui,
    ),
    server(
        "ui_port",
        "HTTP port",
        "Loopback listener port. The running listener remains on its current port until restart.",
        Integer,
        "9749",
        1.0,
        65535.0,
        None,
        "src/ui/config.rs",
        "restart",
        Storage::Ui,
    ),
    env(
        "CBM_MAX_FILE_BYTES",
        "Maximum file bytes",
        "Skip files larger than this limit.",
        "Indexing",
        Integer,
        Some("536870912"),
        1.0,
        MAX_LONG,
        None,
        "src/foundation/limits.c",
    ),
    env(
        "CBM_CYPHER_MAX_DEPTH",
        "Query traversal depth",
        "Maximum variable-length Cypher traversal depth.",
        "Indexing",
        Integer,
        Some("10"),
        1.0,
        INT_MAX,
        None,
        "src/foundation/limits.c",
    ),
    env(
        "CBM_MCP_MAX_DEPTH",
        "MCP traversal depth",
        "Maximum MCP graph traversal depth.",
        "Indexing",
        Integer,
        Some("15"),
        1.0,
        INT_MAX,
        None,
        "src/foundation/limits.c",
    ),
    env(
        "CBM_WORKERS",
        "Indexing workers",
        "Automatic uses available CPU cores and foreground/background policy. Supervisor recovery can still force a single worker.",
        "Resources",
        Integer,
        None,
        1.0,
        256.0,
        None,
        "src/foundation/system_info.c",
    ),
    env(
        "CBM_MEM_BUDGET_MB",
        "Memory budget (MiB)",
        "Automatic uses a RAM-dependent fraction; the result remains capped by physical RAM and the daemon hard limit.",
        "Resources",
        Integer,
        None,
        1.0,
        2147483647.0,
        None,
        "src/foundation/mem.c",
    ),
    env(
        "CBM_SQLITE_MMAP_SIZE",
        "SQLite mapping bytes",
        "Memory mapping limit for new database connections; zero disables mapping.",
        "Resources",
        Integer,
        Some("67108864"),
        0.0,
        MAX_LONG,
        None,
        "src/store/store.c",
    ),
    env(
        "CBM_RETAIN_TOTAL_MB",
        "Retained extraction budget (MiB)",
        "Automatic is the smaller of one eighth of the memory budget and 1024 MiB. Explicit indexing options retain precedence.",
        "Resources",
        Integer,
        None,
        1.0,
        2147483647.0,
        None,
        "src/pipeline/pass_parallel.c",
    ),
    env(
        "CBM_RETAIN_PER_FILE_MB",
        "Retained per-file budget (MiB)",
        "Automatic is the smaller of 32 MiB and the total retention budget. Explicit indexing options retain precedence.",
        "Resources",
        Integer,
        None,
        1.0,
        2147483647.0,
        None,
        "src/pipeline/pass_parallel.c",
    ),
    env(
        "CBM_SEMANTIC_ENABLED",
        "Semantic indexing",
        "Enable optional semantic embedding generation.",
        "Indexing",
        Boolean,
        Some("false"),
        0.0,
        0.0,
        None,
        "src/semantic/semantic.c",
    ),
    env(
        "CBM_SEMANTIC_THRESHOLD",
        "Semantic similarity threshold",
        "Minimum similarity score, greater than zero and at most one.",
        "Indexing",
        Number,
        Some("0.75"),
        0.0,
        1.0,
        None,
        "src/semantic/semantic.c",
    ),
    env(
        "CBM_DUMP_VERIFY_MIN_RATIO",
        "Dump verification ratio",
        "Minimum ratio accepted when verifying an index dump.",
        "Indexing",
        Number,
        Some("0.5"),
        0.0,
        1.0,
        None,
        "src/foundation/dump_verify.c",
    ),
    env(
        "CBM_WATCHER_PRUNE_GRACE_S",
        "Watcher prune grace (seconds)",
        "Grace period before removing stale watcher registrations.",
        "Indexing",
        Integer,
        Some("600"),
        0.0,
        INT_MAX,
        None,
        "src/watcher/watcher.c",
    ),
    env(
        "CBM_DISABLE_LSP_CROSS",
        "Disable cross-file resolution",
        "Disable cross-file LSP resolution. False masks an inherited presence flag, even if its inherited value is zero.",
        "Indexing",
        Boolean,
        Some("false"),
        0.0,
        0.0,
        None,
        "src/pipeline/pipeline.c",
    ),
    env(
        "CBM_TS_TYPE_BUDGET",
        "TypeScript resolver budget",
        "Automatic is 1,000,000 plus 64 times source length; zero means unlimited.",
        "Indexing",
        Integer,
        None,
        0.0,
        INT_MAX,
        None,
        "internal/cbm/lsp/ts_lsp.c",
    ),
    env(
        "CBM_LSP_MAX_WALK_DEPTH",
        "Resolver walk depth",
        "Maximum recursive resolver walk depth.",
        "Indexing",
        Integer,
        Some("512"),
        1.0,
        INT_MAX,
        None,
        "internal/cbm/lsp/scope.h",
    ),
    env(
        "CBM_INDEX_MAX_RESTARTS",
        "Index worker restart limit",
        "Maximum worker restarts. Values start at one to preserve the daemon and MCP consumers' shared behavior.",
        "Indexing",
        Integer,
        Some("100"),
        1.0,
        INT_MAX,
        None,
        "src/mcp/index_repository/supervise.rs; src/daemon/application/jobs.rs",
    ),
    env(
        "CBM_INDEX_WORKER_TIMEOUT_S",
        "Index worker quiet timeout (seconds)",
        "Terminate an index worker that has not reported progress within this period.",
        "Indexing",
        Integer,
        Some("900"),
        1.0,
        (i32::MAX / 1000) as f64,
        None,
        "src/mcp/index_supervisor/mod.rs",
    ),
    env(
        "CBM_STARTUP_TIMEOUT_MS",
        "Startup timeout (milliseconds)",
        "Time allowed for daemon startup.",
        "Server",
        Integer,
        Some("30000"),
        1000.0,
        600000.0,
        None,
        "src/main.c",
    ),
    env(
        "CBM_HOOK_DEADLINE_MS",
        "Hook deadline (milliseconds)",
        "POSIX hook processing deadline; unavailable on Windows.",
        "Server",
        Integer,
        Some("2000"),
        50.0,
        10000.0,
        None,
        "src/cli/hook_augment/platform.rs",
    ),
    env(
        "CBM_UI_MAX_RENDER_NODES",
        "Graph layout node ceiling",
        "Maximum nodes the layout backend may return; frontend render budgets remain separate.",
        "Server",
        Integer,
        Some("10000000"),
        1.0,
        10000000.0,
        None,
        "src/ui/layout.rs",
    ),
    env(
        "CBM_UI_LOG_ROTATE_BYTES",
        "Frontend log rotation bytes",
        "Rotate the frontend compatibility log after this size.",
        "Server",
        Integer,
        Some("5242880"),
        1.0,
        MAX_LONG,
        None,
        "src/ui/logs.rs",
    ),
    env(
        "CBM_LOG_LEVEL",
        "Log level",
        "Daemon log level. Explicit command flags and required worker progress records retain their process-specific policies.",
        "Diagnostics",
        Enum,
        Some("info"),
        0.0,
        0.0,
        Some("debug|info|warn|error|none"),
        "src/foundation/log.c",
    ),
    env(
        "CBM_LOG_FORMAT",
        "Log format",
        "Choose plain text or structured JSON log records.",
        "Diagnostics",
        Enum,
        Some("text"),
        0.0,
        0.0,
        Some("text|json"),
        "src/foundation/log.c",
    ),
    env(
        "CBM_PROFILE",
        "Profiling",
        "Enable performance profiling; the explicit --profile launch flag also enables it.",
        "Diagnostics",
        Boolean,
        Some("false"),
        0.0,
        0.0,
        None,
        "src/foundation/profile.c",
    ),
    env(
        "CBM_DIAGNOSTICS",
        "Diagnostics",
        "Enable runtime diagnostics.",
        "Diagnostics",
        Boolean,
        Some("false"),
        0.0,
        0.0,
        None,
        "src/foundation/diagnostics.c",
    ),
    env(
        "CBM_MEM_STATS",
        "Memory statistics",
        "Emit memory statistics in diagnostics.",
        "Diagnostics",
        Boolean,
        Some("false"),
        0.0,
        0.0,
        None,
        "src/foundation/diagnostics.c",
    ),
    reference(
        "CBM_MEM_PROFILE",
        "Memory profiling",
        "This profiler is not compiled into the shipped application; setting it has no effect in this build.",
        "src/foundation/mem_profile.c",
    ),
    reference(
        "CBM_MEM_PROFILE_MIN",
        "Memory profile minimum bytes",
        "This profiler is not compiled into the shipped application; setting it has no effect in this build.",
        "src/foundation/mem_profile.c",
    ),
    env(
        "CBM_MEM_PHASES",
        "Memory phase diagnostics",
        "Emit indexing memory phase measurements.",
        "Diagnostics",
        Boolean,
        Some("false"),
        0.0,
        0.0,
        None,
        "src/foundation/mem.c",
    ),
    env(
        "CBM_MEM_CENSUS",
        "Memory census",
        "Enable allocation census diagnostics; primarily useful on Windows.",
        "Diagnostics",
        Boolean,
        Some("false"),
        0.0,
        0.0,
        None,
        "src/foundation/mem.c",
    ),
    env(
        "CBM_MI_THREAD_DONE",
        "Allocator thread cleanup",
        "Windows allocator thread cleanup; other platforms do not use this switch.",
        "Resources",
        Boolean,
        Some("true"),
        0.0,
        0.0,
        None,
        "src/foundation/compat_thread.c",
    ),
    reference(
        "CBM_CACHE_DIR",
        "Cache directory",
        "Bootstrap location of indexes and this configuration database. Change the launch environment, then restart.",
        "src/foundation/platform.c",
    ),
    reference(
        "CBM_RUNTIME_DIR",
        "Runtime directory",
        "Bootstrap location of local daemon coordination. Configure in the launch environment.",
        "src/daemon/bootstrap/mod.rs",
    ),
    reference(
        "CBM_ALLOWED_ROOT",
        "Allowed root",
        "Launch-time filesystem boundary. The Config dialog cannot widen permissions.",
        "src/foundation/workspace.c",
    ),
    reference(
        "CBM_INDEX_SUPERVISOR",
        "Index supervisor",
        "Process isolation is a safety boundary; disabling it is refused on physical hosts.",
        "src/mcp/index_supervisor/mod.rs",
    ),
    reference(
        "CBM_HOOK_TIMEOUT_LOG",
        "Hook timeout log path",
        "Launch-time diagnostic output path. Arbitrary write destinations are not editable here.",
        "src/cli/hook_augment/platform.rs",
    ),
    reference(
        "CBM_INDEX_LOG",
        "Index worker log path",
        "Launch-time diagnostic output path; automatic uses the project and current time.",
        "src/mcp/index_repository/report.rs",
    ),
    reference(
        "CBM_MEM_STATS_OUT",
        "Memory statistics output path",
        "Launch-time diagnostic output path. Arbitrary write destinations are not editable here.",
        "src/foundation/mem.c",
    ),
    reference(
        "CBM_LSP_DISABLED",
        "Resolver diagnostic disable",
        "Diagnostic resolver bypass, configured explicitly at launch.",
        "internal/cbm/lsp/ts_lsp.c",
    ),
    reference(
        "CBM_LSP_DEBUG",
        "Resolver debug output",
        "Diagnostic output may expose source information; configured explicitly at launch.",
        "internal/cbm/lsp",
    ),
    reference(
        "CBM_LSP_KOTLIN_AST",
        "Kotlin syntax tree dump",
        "Source-dumping diagnostic, configured explicitly at launch.",
        "internal/cbm/lsp/kotlin_lsp.c",
    ),
];

/// The UI listener settings saved by `ui_enabled` and `ui_port`.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub(crate) struct UiConfig {
    pub(crate) enabled: bool,
    pub(crate) port: i32,
}

/// What the settings read from the rest of the program.
pub(crate) trait Host {
    /// The canonical path of a private cache directory, created on request.
    fn canonical_cache(&self, cache: &Path, create: bool) -> Option<PathBuf>;
    /// The canonical path of an existing path.
    fn canonical_path(&self, path: &Path) -> Option<PathBuf>;
    /// The inherited environment value, when shorter than 256 bytes.
    fn inherited_env(&self, key: &str) -> Option<String>;
    /// The legacy JSON file or defaults, before saved overrides.
    fn legacy_ui(&self) -> UiConfig;
    /// The active `CBMLogLevel`.
    fn log_level(&self) -> u32;
    fn log_format_json(&self) -> bool;
}

/// Saved settings as one process read them at startup. They are immutable
/// for the process and never enter the inherited environment.
pub(crate) struct Process {
    cache: PathBuf,
    initial: Vec<Option<String>>,
    overrides: Vec<Option<CString>>,
}

/// The caller's view of the running process.
pub(crate) struct Runtime<'a> {
    pub(crate) host: &'a dyn Host,
    pub(crate) process: Option<&'a Process>,
    /// The bound port of the HTTP listener, or 0.
    pub(crate) http_port: i32,
}

fn config_db(canonical: &Path) -> Option<OsString> {
    let path = db_path(canonical);
    (path.len() < PATH_CAP).then_some(path)
}

const SCHEMA: &str = "BEGIN IMMEDIATE;\
CREATE TABLE IF NOT EXISTS runtime_settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);\
CREATE TABLE IF NOT EXISTS runtime_settings_revision(id INTEGER PRIMARY KEY \
CHECK(id=1),revision INTEGER NOT NULL);\
INSERT OR IGNORE INTO runtime_settings_revision VALUES(1,0);\
CREATE TRIGGER IF NOT EXISTS settings_insert AFTER INSERT ON runtime_settings BEGIN \
UPDATE runtime_settings_revision SET revision=revision+1 WHERE id=1; END;\
CREATE TRIGGER IF NOT EXISTS settings_update AFTER UPDATE ON runtime_settings BEGIN \
UPDATE runtime_settings_revision SET revision=revision+1 WHERE id=1; END;\
CREATE TRIGGER IF NOT EXISTS settings_delete AFTER DELETE ON runtime_settings BEGIN \
UPDATE runtime_settings_revision SET revision=revision+1 WHERE id=1; END;\
CREATE TRIGGER IF NOT EXISTS config_settings_insert AFTER INSERT ON config BEGIN UPDATE \
runtime_settings_revision SET revision=revision+1 WHERE id=1; END;\
CREATE TRIGGER IF NOT EXISTS config_settings_update AFTER UPDATE ON config BEGIN UPDATE \
runtime_settings_revision SET revision=revision+1 WHERE id=1; END;\
CREATE TRIGGER IF NOT EXISTS config_settings_delete AFTER DELETE ON config BEGIN UPDATE \
runtime_settings_revision SET revision=revision+1 WHERE id=1; END;COMMIT;";

/// A read-write connection with the settings schema in place.
fn open(host: &dyn Host, cache: &Path) -> Option<Connection> {
    let length = cache.as_os_str().len();
    if length == 0 || length + 12 >= PATH_CAP {
        return None;
    }
    let canonical = host.canonical_cache(cache, true)?;
    config_db(&canonical)?;
    let db = ConfigStore::open(&canonical)?.into_connection();
    db.execute_batch(SCHEMA).ok()?;
    Some(db)
}

fn read_value(db: Option<&Connection>, setting: &Setting) -> Option<String> {
    let sql = if setting.storage == Storage::Config {
        "SELECT value FROM config WHERE key=?"
    } else {
        "SELECT value FROM runtime_settings WHERE key=?"
    };
    let mut statement = db?.prepare(sql).ok()?;
    let mut rows = statement.query([Text(setting.key.as_bytes())]).ok()?;
    let value = column_text(rows.next().ok()??.get_ref(0).ok()?)?;
    (value.len() < VALUE_CAP)
        .then(|| String::from_utf8_lossy(&value).into_owned())
}

fn valid_value(setting: &Setting, value: &str) -> bool {
    if value.len() >= VALUE_CAP {
        return false;
    }
    match setting.kind {
        Kind::Boolean => return matches!(value, "true" | "false"),
        Kind::Enum => {
            return setting
                .options
                .is_some_and(|options| options.split('|').any(|o| o == value));
        }
        _ => {}
    }
    let bytes = value.as_bytes();
    if bytes.is_empty() || !bytes.iter().all(|b| b"+-0123456789.eE".contains(b))
    {
        return false;
    }
    let number = if setting.kind == Kind::Integer {
        // strtoll with errno: every byte parsed and no overflow.
        match strtoll(bytes, i64::MIN, i64::MAX) {
            (integer, end, false) if end == bytes.len() => integer as f64,
            _ => return false,
        }
    } else {
        let Ok(number) = value.parse::<f64>() else {
            return false;
        };
        // strtod reports ERANGE when a nonzero input underflows.
        let nonzero_digits = bytes
            .iter()
            .take_while(|b| !matches!(b, b'e' | b'E'))
            .any(|b| matches!(b, b'1'..=b'9'));
        if nonzero_digits && number.abs() < f64::MIN_POSITIVE {
            return false;
        }
        number
    };
    if setting.key == "CBM_SEMANTIC_THRESHOLD" && number <= 0.0 {
        return false;
    }
    number.is_finite() && number >= setting.minimum && number <= setting.maximum
}

fn bool_text(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

fn inherited_value(host: &dyn Host, setting: &Setting) -> Option<String> {
    let out = host.inherited_env(setting.key)?;
    if setting.storage == Storage::Reference {
        return Some(out);
    }
    let bytes = out.as_bytes();
    let startup = setting.key == "CBM_STARTUP_TIMEOUT_MS";
    let mmap_size = setting.key == "CBM_SQLITE_MMAP_SIZE";
    if startup || mmap_size || setting.key == "CBM_HOOK_DEADLINE_MS" {
        let (mut number, end, overflow) = strtoll(bytes, i64::MIN, i64::MAX);
        let strict = !startup && !mmap_size;
        let plain = bytes.iter().all(|b| b"+-0123456789".contains(b));
        if end == 0 || end != bytes.len() || (strict && (overflow || !plain)) {
            return Some(out);
        }
        if startup && number <= 0 {
            return Some(out);
        }
        number = number.max(setting.minimum as i64);
        if !mmap_size {
            number = number.min(setting.maximum as i64);
        }
        return Some(number.to_string());
    }
    if setting.kind == Kind::Boolean {
        let first = bytes.first().copied();
        let enabled = match setting.key {
            "CBM_DISABLE_LSP_CROSS" => true,
            "CBM_PROFILE" => first.is_some_and(|b| b != b'0'),
            "CBM_DIAGNOSTICS" => matches!(out.as_str(), "1" | "true"),
            "CBM_MI_THREAD_DONE" => first != Some(b'0'),
            _ => first == Some(b'1'),
        };
        return Some(bool_text(enabled).to_owned());
    }
    let mut normalized = out.clone();
    let log_level = setting.key == "CBM_LOG_LEVEL";
    if log_level || setting.key == "CBM_LOG_FORMAT" {
        normalized.make_ascii_lowercase();
    }
    if log_level && let [digit @ b'0'..=b'4'] = normalized.as_bytes() {
        normalized = LOG_LEVELS[usize::from(digit - b'0')].to_owned();
    }
    // Legacy readers have different permissive parsing rules. Preserve an
    // unrecognized inherited input instead of claiming the default is
    // active; the snapshot marks an unverified effective value.
    Some(if valid_value(setting, &normalized) {
        normalized
    } else {
        out
    })
}

struct Desired {
    value: Option<String>,
    saved: bool,
    source: &'static str,
}

fn desired_value(
    db: Option<&Connection>,
    host: &dyn Host,
    setting: &Setting,
) -> Desired {
    let mut saved = (setting.storage != Storage::Reference)
        .then(|| read_value(db, setting))
        .flatten();
    if setting.storage == Storage::Config && setting.kind == Kind::Boolean {
        saved = saved.map(|value| match value.as_str() {
            "1" | "on" => "true".to_owned(),
            "0" | "off" => "false".to_owned(),
            _ => value,
        });
    }
    if let Some(value) = saved.filter(|value| valid_value(setting, value)) {
        return Desired {
            value: Some(value),
            saved: true,
            source: if setting.storage == Storage::Config {
                "config"
            } else {
                "saved override"
            },
        };
    }
    match setting.storage {
        Storage::Env | Storage::Reference => {
            if let Some(value) = inherited_value(host, setting) {
                return Desired {
                    value: Some(value),
                    saved: false,
                    source: "environment",
                };
            }
        }
        Storage::Ui => {
            let legacy = host.legacy_ui();
            return Desired {
                value: Some(if setting.key == "ui_enabled" {
                    bool_text(legacy.enabled).to_owned()
                } else {
                    legacy.port.to_string()
                }),
                saved: false,
                source: "legacy config / default",
            };
        }
        Storage::Config => {}
    }
    Desired {
        value: setting.default.map(str::to_owned),
        saved: false,
        source: "default",
    }
}

// A process killed mid-write leaves a hot rollback journal, and a read-only
// connection cannot roll it back (SQLITE_READONLY_ROLLBACK): every later
// start failed with "could not load saved runtime settings" until something
// opened the database read-write, and nothing did. One read-write open that
// reads the schema makes SQLite roll the interrupted write back. A journal is
// hot only while no live writer holds its lock, so this never undoes a write
// in progress; a live writer takes the busy path instead.
fn recover_hot_journal(path: &OsString) -> bool {
    let recovered =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .is_ok_and(|db| {
                wait_for_writers(&db);
                db.execute_batch("SELECT count(*) FROM sqlite_master")
                    .is_ok()
            });
    let mut journal = path.clone().into_encoded_bytes();
    journal.extend_from_slice(b"-journal");
    let journal = CString::new(journal).unwrap_or_default();
    if recovered {
        log::event(
            Level::Warn,
            c"config_db.hot_journal_recovered",
            (c"journal", journal.as_c_str()),
            Some((c"action", c"rolled back an interrupted settings write")),
        );
    } else {
        // Still fatal for the caller: without the rollback the saved
        // settings cannot be read consistently, and guessing them is worse.
        log::event(
            Level::Error,
            c"config_db.hot_journal_unrecovered",
            (c"journal", journal.as_c_str()),
            Some((
                c"hint",
                c"an interrupted settings write could not be rolled back; make the settings directory writable and retry",
            )),
        );
    }
    recovered
}

/// A read-only connection holding one read snapshot (BEGIN and a schema
/// read). The error says whether a hot journal blocked the read.
fn open_snapshot(path: &OsString) -> Result<Connection, bool> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| false)?;
    wait_for_writers(&db);
    match db.execute_batch("BEGIN; SELECT count(*) FROM sqlite_master") {
        Ok(()) => Ok(db),
        Err(error) => Err(error.sqlite_error().is_some_and(|error| {
            error.extended_code == ffi::SQLITE_READONLY_ROLLBACK
        })),
    }
}

/// A writer mid-commit is waited out; a database still locked after the
/// bound is an error, not an absent override.
fn read_snapshot(path: &OsString) -> Option<Connection> {
    match open_snapshot(path) {
        Ok(db) => Some(db),
        Err(true) if recover_hot_journal(path) => open_snapshot(path).ok(),
        Err(_) => None,
    }
}

impl Process {
    /// Reads the saved settings of the cache at canonical path `cache`.
    pub(crate) fn load(host: &dyn Host, cache: PathBuf) -> Option<Self> {
        let path = config_db(&cache)?;
        // The snapshot read happens before individual optional tables are
        // queried; failing here exits the whole process.
        let db = if Path::new(&path).exists() {
            Some(read_snapshot(&path)?)
        } else {
            None
        };
        let mut initial = Vec::with_capacity(SETTINGS.len());
        let mut overrides = Vec::with_capacity(SETTINGS.len());
        for setting in &SETTINGS {
            let desired = desired_value(db.as_ref(), host, setting);
            overrides.push(
                (desired.saved && setting.storage == Storage::Env)
                    .then(|| desired.value.clone())
                    .flatten()
                    .and_then(|value| CString::new(value).ok()),
            );
            initial.push(desired.value);
        }
        if let Some(db) = db {
            db.execute_batch("COMMIT").ok()?;
        }
        Some(Self {
            cache,
            initial,
            overrides,
        })
    }

    /// The canonical cache directory these settings were read from.
    pub(crate) fn cache(&self) -> &Path {
        &self.cache
    }

    /// The process's value for environment variable `key`, when a saved
    /// override handles it. `Some(None)` masks an inherited presence flag.
    pub(crate) fn resolve(&self, key: &[u8]) -> Option<Option<&CStr>> {
        let (setting, value) =
            SETTINGS
                .iter()
                .zip(&self.overrides)
                .find(|(setting, value)| {
                    value.is_some() && setting.key.as_bytes() == key
                })?;
        let value = value.as_deref()?;
        Some(if setting.kind != Kind::Boolean {
            Some(value)
        } else if value == c"true" {
            Some(c"1")
        } else if setting.key == "CBM_DISABLE_LSP_CROSS" {
            None
        } else {
            Some(c"0")
        })
    }
}

fn revision(db: &Connection) -> String {
    db.query_row(
        "SELECT revision FROM runtime_settings_revision WHERE id=1",
        [],
        |row| row.get::<_, i64>(0),
    )
    .map(|revision| revision.to_string())
    .unwrap_or_default()
}

fn editable(setting: &Setting) -> bool {
    let unavailable = if cfg!(windows) {
        "CBM_HOOK_DEADLINE_MS"
    } else {
        "CBM_MI_THREAD_DONE"
    };
    setting.storage != Storage::Reference && setting.key != unavailable
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Item<'a> {
    key: &'a str,
    label: &'a str,
    description: &'a str,
    category: &'a str,
    #[serde(rename = "type")]
    kind: &'a str,
    default_value: Option<&'a str>,
    value: Option<&'a str>,
    #[serde(rename = "override")]
    saved: Option<&'a str>,
    effective: Option<&'a str>,
    effective_known: bool,
    source: &'a str,
    apply_mode: &'a str,
    source_file: &'a str,
    pending_restart: bool,
    editable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    read_only_reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    environment: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cli: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    minimum: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    maximum: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    options: Option<Vec<&'a str>>,
}

#[derive(Serialize)]
struct Snapshot<'a> {
    revision: String,
    precedence: &'a str,
    settings: Vec<Item<'a>>,
}

fn snapshot(
    db: &Connection,
    runtime: &Runtime<'_>,
    cache: &Path,
) -> Option<String> {
    let host = runtime.host;
    let process = runtime.process.filter(|process| {
        host.canonical_path(cache)
            .is_some_and(|canonical| canonical == process.cache)
    });
    let desired: Vec<Desired> = SETTINGS
        .iter()
        .map(|setting| desired_value(Some(db), host, setting))
        .collect();
    let bound_port = runtime.http_port.to_string();
    let mut items = Vec::with_capacity(SETTINGS.len());
    for (index, (setting, desired)) in SETTINGS.iter().zip(&desired).enumerate()
    {
        let restart = setting.apply_mode == "restart";
        let value = desired.value.as_deref();
        let mut effective = value;
        if let Some(process) = process {
            if restart {
                effective = process.initial[index].as_deref();
            }
            if runtime.http_port > 0 && setting.storage == Storage::Ui {
                effective = Some(if setting.key == "ui_port" {
                    bound_port.as_str()
                } else {
                    "true"
                });
            }
        }
        let baseline = effective;
        if process.is_some() {
            if setting.key == "CBM_LOG_LEVEL" {
                let level = LOG_LEVELS.get(host.log_level() as usize);
                effective = level.copied().or(effective);
            }
            if setting.key == "CBM_LOG_FORMAT" {
                effective = Some(if host.log_format_json() {
                    "json"
                } else {
                    "text"
                });
            }
        }
        let editable = editable(setting);
        let numeric = matches!(setting.kind, Kind::Integer | Kind::Number);
        items.push(Item {
            key: setting.key,
            label: setting.label,
            description: setting.description,
            category: setting.category,
            kind: setting.kind.name(),
            default_value: setting.default,
            value,
            saved: value.filter(|_| desired.saved),
            effective,
            effective_known: setting.storage != Storage::Env
                || effective.is_none_or(|value| valid_value(setting, value)),
            source: desired.source,
            apply_mode: setting.apply_mode,
            source_file: setting.source_file,
            pending_restart: restart && value != baseline,
            editable,
            read_only_reason: (!editable).then_some(setting.description),
            environment: matches!(
                setting.storage,
                Storage::Env | Storage::Reference
            )
            .then_some(setting.key),
            cli: matches!(setting.storage, Storage::Config | Storage::Ui)
                .then(|| format!("config set {} <value>", setting.key)),
            minimum: numeric.then_some(setting.minimum),
            maximum: numeric.then_some(setting.maximum),
            options: setting.options.map(|options| options.split('|').collect()),
        });
    }
    serde_json::to_string(&Snapshot {
        revision: revision(db),
        precedence: "Explicit CLI/UI configuration writes share one store; saved environment overrides take precedence over inherited environment after restart. Per-command flags and supervisor safety limits retain precedence.",
        settings: items,
    })
    .ok()
}

/// The settings of the cache at `cache` as the JSON the Config dialog reads.
pub(crate) fn get_json(runtime: &Runtime<'_>, cache: &Path) -> Option<String> {
    let db = open(runtime.host, cache)?;
    db.execute_batch("BEGIN").ok()?;
    let json = snapshot(&db, runtime, cache);
    let _ = db.execute_batch("COMMIT");
    json
}

/// JSON that keeps duplicate object keys, which the request checks reject.
enum Json {
    Null,
    Text(String),
    Object(Vec<(String, Json)>),
    Other,
}

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct JsonVisitor;

        impl<'de> Visitor<'de> for JsonVisitor {
            type Value = Json;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a JSON value")
            }

            fn visit_unit<E>(self) -> Result<Json, E> {
                Ok(Json::Null)
            }

            fn visit_bool<E>(self, _: bool) -> Result<Json, E> {
                Ok(Json::Other)
            }

            fn visit_i64<E>(self, _: i64) -> Result<Json, E> {
                Ok(Json::Other)
            }

            fn visit_u64<E>(self, _: u64) -> Result<Json, E> {
                Ok(Json::Other)
            }

            fn visit_f64<E>(self, _: f64) -> Result<Json, E> {
                Ok(Json::Other)
            }

            fn visit_str<E>(self, text: &str) -> Result<Json, E> {
                Ok(Json::Text(text.to_owned()))
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut items: A,
            ) -> Result<Json, A::Error> {
                while items.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Json::Other)
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut entries: A,
            ) -> Result<Json, A::Error> {
                let mut members = Vec::new();
                while let Some(member) = entries.next_entry()? {
                    members.push(member);
                }
                Ok(Json::Object(members))
            }
        }

        deserializer.deserialize_any(JsonVisitor)
    }
}

fn member<'a>(members: &'a [(String, Json)], name: &str) -> Option<&'a Json> {
    members
        .iter()
        .find_map(|(key, value)| (key == name).then_some(value))
}

/// The revision and changes of a well-formed request body.
fn request(root: Option<&Json>) -> Option<(&str, &[(String, Json)])> {
    let Some(Json::Object(members)) = root else {
        return None;
    };
    match (member(members, "revision"), member(members, "changes")) {
        (Some(Json::Text(revision)), Some(Json::Object(changes)))
            if members.len() == 2
                && !changes.is_empty()
                && changes.len() <= SETTINGS.len() =>
        {
            Some((revision, changes))
        }
        _ => None,
    }
}

fn error_json(status: u16, message: &str) -> (u16, Option<String>) {
    #[derive(Serialize)]
    struct Failure<'a> {
        error: &'a str,
    }
    (
        status,
        serde_json::to_string(&Failure { error: message }).ok(),
    )
}

// An unchanged value is not rewritten: the UPDATE would still fire the
// revision trigger, so every `daemon start` on a UI build committed (journal
// and fsync) and locked out concurrent readers although nothing changed.
fn write_value(db: &Connection, setting: &Setting, value: Option<&str>) -> bool {
    let key = Text(setting.key.as_bytes());
    let table = if setting.storage == Storage::Config {
        "config"
    } else {
        "runtime_settings"
    };
    match value {
        Some(value) => db.execute(
            &format!(
                "INSERT INTO {table}(key,value) VALUES(?,?) ON CONFLICT(key) DO \
                 UPDATE SET value=excluded.value WHERE value IS NOT excluded.value"
            ),
            [key, Text(value.as_bytes())],
        ),
        None => db.execute(&format!("DELETE FROM {table} WHERE key=?"), [key]),
    }
    .is_ok()
}

/// Applies one batch of changes from the Config dialog. Returns the HTTP
/// status (200, 400 for an invalid batch, 409 for a stale revision, 500 for
/// a storage failure) and the response JSON. A batch either commits
/// completely or changes nothing.
pub(crate) fn apply_json(
    runtime: &Runtime<'_>,
    cache: &Path,
    body: Option<&[u8]>,
) -> (u16, Option<String>) {
    let Some(body) =
        body.filter(|body| !body.is_empty() && body.len() <= BODY_CAP)
    else {
        return error_json(400, "Invalid configuration request.");
    };
    let root = serde_json::from_slice::<Json>(body).ok();
    let Some((expected, changes)) = request(root.as_ref()) else {
        return error_json(
            400,
            "Expected revision and a non-empty changes object.",
        );
    };
    if expected.is_empty()
        || expected.len() >= 32
        || !expected.bytes().all(|byte| byte.is_ascii_digit())
    {
        return error_json(400, "Invalid configuration revision.");
    }
    let mut values: Vec<Option<Option<&str>>> = vec![None; SETTINGS.len()];
    for (name, value) in changes {
        let found = SETTINGS
            .iter()
            .position(|setting| setting.key == name)
            .filter(|&found| {
                editable(&SETTINGS[found]) && values[found].is_none()
            });
        let value = match value {
            Json::Null => Some(None),
            Json::Text(text) => Some(Some(text.as_str())),
            _ => None,
        };
        let (Some(found), Some(value)) = (found, value) else {
            return invalid_change();
        };
        if value.is_some_and(|value| !valid_value(&SETTINGS[found], value)) {
            return invalid_change();
        }
        values[found] = Some(value);
    }
    let Some(db) = open(runtime.host, cache)
        .filter(|db| db.execute_batch("BEGIN IMMEDIATE").is_ok())
    else {
        return error_json(500, "Configuration storage unavailable.");
    };
    if expected != revision(&db) {
        let _ = db.execute_batch("ROLLBACK");
        return error_json(
            409,
            "Configuration changed in another window or command. Reload before saving.",
        );
    }
    let written =
        SETTINGS
            .iter()
            .zip(values.iter().copied())
            .all(|(setting, value)| {
                value.is_none_or(|value| write_value(&db, setting, value))
            });
    let result = written
        .then(|| snapshot(&db, runtime, cache))
        .flatten()
        .filter(|_| db.execute_batch("COMMIT").is_ok());
    if result.is_none() {
        let _ = db.execute_batch("ROLLBACK");
        return error_json(
            500,
            "Could not save configuration; no changes were saved.",
        );
    }
    (200, result)
}

fn invalid_change() -> (u16, Option<String>) {
    error_json(
        400,
        "Unknown, read-only, duplicate or invalid setting; no changes were saved.",
    )
}

fn ui_settings() -> impl Iterator<Item = &'static Setting> {
    SETTINGS
        .iter()
        .filter(|setting| setting.storage == Storage::Ui)
}

/// Replaces the fields of `config` that have a valid saved override.
pub(crate) fn load_ui(host: &dyn Host, cache: &Path, config: &mut UiConfig) {
    let Some(canonical) = host.canonical_cache(cache, false) else {
        return;
    };
    // Without the wait and the hot-journal recovery, a concurrent commit or
    // an interrupted write made every read fail and the caller silently kept
    // its defaults.
    let Some(db) = config_db(&canonical).and_then(|path| read_snapshot(&path))
    else {
        return;
    };
    for setting in ui_settings() {
        let Some(value) = read_value(Some(&db), setting)
            .filter(|value| valid_value(setting, value))
        else {
            continue;
        };
        if setting.key == "ui_enabled" {
            config.enabled = value == "true";
        } else if let Some(port) = strtol(value.as_bytes()) {
            config.port = port as std::ffi::c_int;
        }
    }
    let _ = db.execute_batch("COMMIT");
}

/// Saves both UI settings in one transaction.
pub(crate) fn save_ui(host: &dyn Host, cache: &Path, config: UiConfig) -> bool {
    if !(1..=65535).contains(&config.port) {
        return false;
    }
    let Some(db) = open(host, cache) else {
        return false;
    };
    let port = config.port.to_string();
    let saved = db.execute_batch("BEGIN IMMEDIATE").is_ok()
        && ui_settings().all(|setting| {
            let value = if setting.key == "ui_enabled" {
                bool_text(config.enabled)
            } else {
                &port
            };
            write_value(&db, setting, Some(value))
        })
        && db.execute_batch("COMMIT").is_ok();
    if !saved {
        let _ = db.execute_batch("ROLLBACK");
    }
    saved
}

#[cfg(test)]
#[path = "runtime_test.rs"]
mod tests;
