use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::rc::Rc;

use serde_json::Value;

use super::*;
use crate::settings::test_dir::TestDir;

struct TestHost {
    env: RefCell<HashMap<&'static str, &'static str>>,
    legacy: Cell<UiConfig>,
    log_level: u32,
    log_json: bool,
}

impl Host for TestHost {
    fn canonical_cache(&self, cache: &Path, create: bool) -> Option<PathBuf> {
        if create {
            let _ = fs::create_dir_all(cache);
        }
        self.canonical_path(cache).filter(|path| path.is_dir())
    }

    fn canonical_path(&self, path: &Path) -> Option<PathBuf> {
        crate::settings::test_dir::canonical(path).ok()
    }

    fn inherited_env(&self, key: &str) -> Option<String> {
        self.env.borrow().get(key).map(|value| (*value).to_owned())
    }

    fn legacy_ui(&self) -> UiConfig {
        self.legacy.get()
    }

    fn log_level(&self) -> u32 {
        self.log_level
    }

    fn log_format_json(&self) -> bool {
        self.log_json
    }
}

/// One cache directory and the process state C kept in globals.
struct Fixture {
    dir: TestDir,
    host: TestHost,
    process: Option<Process>,
    http_port: i32,
}

impl Fixture {
    fn new() -> Self {
        Self {
            dir: TestDir::new("settings"),
            host: TestHost {
                env: RefCell::default(),
                legacy: Cell::new(UiConfig {
                    enabled: false,
                    port: 9749,
                }),
                log_level: 1,
                log_json: false,
            },
            process: None,
            http_port: 0,
        }
    }

    fn cache(&self) -> &Path {
        self.dir.path()
    }

    fn setenv(&self, key: &'static str, value: &'static str) {
        self.host.env.borrow_mut().insert(key, value);
    }

    fn runtime(&self) -> Runtime<'_> {
        Runtime {
            host: &self.host,
            process: self.process.as_ref(),
            http_port: self.http_port,
        }
    }

    /// `cbm_runtime_settings_init` on a process that has not started yet.
    fn init(&mut self) -> bool {
        let cache = self.cache().to_owned();
        self.init_at(&cache)
    }

    fn init_at(&mut self, cache: &Path) -> bool {
        self.process = self
            .host
            .canonical_cache(cache, true)
            .and_then(|canonical| Process::load(&self.host, canonical));
        self.process.is_some()
    }

    fn snapshot(&self) -> Value {
        self.snapshot_at(self.cache())
    }

    fn snapshot_at(&self, cache: &Path) -> Value {
        let json = get_json(&self.runtime(), cache).unwrap();
        serde_json::from_str(&json).unwrap()
    }

    fn revision(&self) -> String {
        self.snapshot()["revision"].as_str().unwrap().to_owned()
    }

    /// Applies `changes` against the current revision; the HTTP status.
    fn apply(&self, changes: &str) -> u16 {
        self.apply_at(self.cache(), changes)
    }

    fn apply_at(&self, cache: &Path, changes: &str) -> u16 {
        let revision = self.snapshot_at(cache)["revision"].clone();
        let request =
            format!(r#"{{"revision":{revision},"changes":{changes}}}"#);
        let (status, json) =
            apply_json(&self.runtime(), cache, Some(request.as_bytes()));
        assert!(json.is_some());
        status
    }

    /// `cbm_ui_config_load`: the legacy baseline, then saved overrides.
    fn ui(&self) -> UiConfig {
        let mut config = self.host.legacy_ui();
        load_ui(&self.host, self.cache(), &mut config);
        config
    }

    fn save_ui(&self, enabled: bool, port: i32) -> bool {
        save_ui(&self.host, self.cache(), UiConfig { enabled, port })
    }

    fn resolve(&self, key: &str) -> Option<Option<&str>> {
        let resolved = self.process.as_ref()?.resolve(key.as_bytes())?;
        Some(resolved.map(|value| value.to_str().unwrap()))
    }

    fn db(&self) -> Connection {
        Connection::open(self.cache().join("_config.db")).unwrap()
    }
}

fn item<'a>(snapshot: &'a Value, key: &str) -> Option<&'a Value> {
    snapshot["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["key"] == key)
}

fn field<'a>(snapshot: &'a Value, key: &str, name: &str) -> &'a Value {
    &item(snapshot, key).unwrap()[name]
}

// C test runtime_settings_atomic_validation_and_conflict.
#[test]
fn atomic_validation_and_conflict() {
    let fixture = Fixture::new();
    let revision = fixture.revision();
    assert_eq!(
        fixture.apply(r#"{"auto_index":"true","CBM_WORKERS":"999"}"#),
        400
    );
    let after = fixture.snapshot();
    assert_eq!(field(&after, "auto_index", "value"), "false");
    assert_eq!(after["revision"], revision.as_str());
    assert_eq!(
        fixture.apply(
            r#"{"auto_index":"true","CBM_WORKERS":"4","CBM_SQLITE_MMAP_SIZE":"0"}"#
        ),
        200
    );
    let stale = format!(
        r#"{{"revision":"{revision}","changes":{{"auto_index":"false"}}}}"#
    );
    let (status, json) =
        apply_json(&fixture.runtime(), fixture.cache(), Some(stale.as_bytes()));
    assert_eq!(status, 409);
    assert_eq!(
        json.unwrap(),
        r#"{"error":"Configuration changed in another window or command. Reload before saving."}"#
    );
    let store = ConfigStore::open(fixture.cache()).unwrap();
    assert!(store.get_bool(b"auto_index", false));
}

// C test runtime_settings_strict_allowlist_and_types.
#[test]
fn strict_allowlist_and_types() {
    let fixture = Fixture::new();
    for invalid in [
        r#"{"CBM_TEST_CRASH_ON":"1"}"#,
        r#"{"CBM_WALK_DEFS_MAX":"1024"}"#,
        r#"{"CBM_CACHE_DIR":"/tmp/no"}"#,
        r#"{"CBM_WORKERS":4}"#,
        r#"{"CBM_WORKERS":"4","CBM_WORKERS":"8"}"#,
        r#"{"CBM_SEMANTIC_THRESHOLD":"NaN"}"#,
        r#"{"CBM_SEMANTIC_THRESHOLD":"0"}"#,
        r#"{"CBM_LOG_LEVEL":"secret"}"#,
        r#"{"auto_index":"1"}"#,
        r#"{"ui_port":"65536"}"#,
        r#"{"CBM_MEM_STATS_OUT":"/tmp/out"}"#,
        // Beyond the C list: values C's strtoll and strtod reject.
        r#"{"CBM_WORKERS":" 4"}"#,
        r#"{"CBM_WORKERS":"4e0"}"#,
        r#"{"CBM_WORKERS":"99999999999999999999"}"#,
        r#"{"CBM_DUMP_VERIFY_MIN_RATIO":"1e-999"}"#,
        r#"{"CBM_DUMP_VERIFY_MIN_RATIO":"1e"}"#,
        r#"{"CBM_WORKERS":"4\u0000"}"#,
        r#"{"CBM_WORKERS\u0000":"4"}"#,
    ] {
        assert_eq!(fixture.apply(invalid), 400, "{invalid}");
    }
    assert_eq!(
        fixture.apply(
            r#"{"CBM_WORKERS":"+4","CBM_DUMP_VERIFY_MIN_RATIO":".5","CBM_SEMANTIC_THRESHOLD":"1e0"}"#
        ),
        200
    );
    let snapshot = fixture.snapshot();
    assert!(item(&snapshot, "CBM_TEST_CRASH_ON").is_none());
    assert!(item(&snapshot, "CBM_WALK_DEFS_MAX").is_none());
    assert_eq!(field(&snapshot, "CBM_CACHE_DIR", "editable"), false);
}

#[test]
fn malformed_requests_name_the_first_failed_check() {
    let fixture = Fixture::new();
    let apply = |body: Option<&[u8]>| {
        let (status, json) =
            apply_json(&fixture.runtime(), fixture.cache(), body);
        (status, json.unwrap())
    };
    let request = r#"{"error":"Invalid configuration request."}"#;
    let shape =
        r#"{"error":"Expected revision and a non-empty changes object."}"#;
    let revision = r#"{"error":"Invalid configuration revision."}"#;
    assert_eq!(apply(None), (400, request.to_owned()));
    assert_eq!(apply(Some(b"")), (400, request.to_owned()));
    assert_eq!(apply(Some(&[b' '; 32769])), (400, request.to_owned()));
    for body in [
        "{}",
        "[]",
        "not json",
        r#"{"revision":"0","changes":{}}"#,
        r#"{"revision":0,"changes":{"auto_index":"true"}}"#,
        r#"{"revision":"0","changes":{"auto_index":"true"},"extra":1}"#,
        r#"{"revision":"0","revision":"0"}"#,
        r#"{"revision":"0","changes":{"auto_index":"true"}} x"#,
    ] {
        assert_eq!(apply(Some(body.as_bytes())), (400, shape.to_owned()));
    }
    for bad in ["", "1x", "-1", "00000000000000000000000000000000"] {
        let body = format!(
            r#"{{"revision":"{bad}","changes":{{"auto_index":"true"}}}}"#
        );
        assert_eq!(apply(Some(body.as_bytes())), (400, revision.to_owned()));
    }
    // Nothing above opened storage.
    assert!(!fixture.cache().join("_config.db").exists());
}

#[test]
fn snapshot_json_matches_the_c_writer() {
    let fixture = Fixture::new();
    let json = get_json(&fixture.runtime(), fixture.cache()).unwrap();
    assert!(json.starts_with(
        r#"{"revision":"0","precedence":"Explicit CLI/UI configuration writes share one store; "#
    ));
    // Field order, null values and the real-number form of yyjson.
    assert!(json.contains(
        r#"{"key":"auto_index_limit","label":"Automatic indexing file limit","description":"Maximum discovered files for automatic indexing of a new project.","category":"Indexing","type":"integer","defaultValue":"50000","value":"50000","override":null,"effective":"50000","effectiveKnown":true,"source":"default","applyMode":"next-session","sourceFile":"src/mcp/server/session.rs","pendingRestart":false,"editable":true,"cli":"config set auto_index_limit <value>","minimum":1.0,"maximum":2147483647.0}"#
    ));
    assert!(json.contains(
        r#""editable":true,"cli":"config set ui-lang <value>","options":["auto","en","zh"]}"#
    ));
    assert!(json.contains(
        r#"{"key":"CBM_WORKERS","label":"Indexing workers","description":"Automatic uses available CPU cores and foreground/background policy. Supervisor recovery can still force a single worker.","category":"Resources","type":"integer","defaultValue":null,"value":null,"override":null,"effective":null,"effectiveKnown":true,"source":"default","applyMode":"restart","sourceFile":"src/foundation/system_info.c","pendingRestart":false,"editable":true,"environment":"CBM_WORKERS","minimum":1.0,"maximum":256.0}"#
    ));
    assert!(json.contains(
        r#""editable":false,"readOnlyReason":"Bootstrap location of local daemon coordination. Configure in the launch environment.","environment":"CBM_RUNTIME_DIR"}"#
    ));
    if c_long::MAX as i128 > i32::MAX as i128 {
        assert!(json.contains(r#""minimum":0.0,"maximum":9007199254740991.0}"#));
    }
    assert_eq!(
        fixture.snapshot()["settings"].as_array().unwrap().len(),
        SETTINGS.len()
    );
}

// C test runtime_settings_snapshot_false_mask_reset_and_real_consumer. The
// C consumers (cbm_runtime_getenv, cbm_max_file_bytes) read through the
// resolver that `Process::resolve` backs.
#[test]
fn snapshot_false_mask_and_reset() {
    let mut fixture = Fixture::new();
    fixture.setenv("CBM_WORKERS", "2");
    fixture.setenv("CBM_DISABLE_LSP_CROSS", "0");
    assert_eq!(
        fixture.apply(
            r#"{"CBM_WORKERS":"4","CBM_DISABLE_LSP_CROSS":"false","CBM_MAX_FILE_BYTES":"4096"}"#
        ),
        200
    );
    assert!(fixture.init());
    assert_eq!(fixture.resolve("CBM_WORKERS"), Some(Some("4")));
    assert_eq!(fixture.resolve("CBM_DISABLE_LSP_CROSS"), Some(None));
    assert_eq!(fixture.resolve("CBM_MAX_FILE_BYTES"), Some(Some("4096")));
    assert_eq!(fixture.resolve("CBM_MCP_MAX_DEPTH"), None);
    assert_eq!(fixture.resolve("PATH"), None);
    assert_eq!(
        fixture.apply(r#"{"CBM_WORKERS":"8","CBM_DISABLE_LSP_CROSS":null}"#),
        200
    );
    assert_eq!(fixture.resolve("CBM_WORKERS"), Some(Some("4")));
    let snapshot = fixture.snapshot();
    assert_eq!(field(&snapshot, "CBM_WORKERS", "effective"), "4");
    assert_eq!(field(&snapshot, "CBM_WORKERS", "value"), "8");
    assert_eq!(field(&snapshot, "CBM_WORKERS", "pendingRestart"), true);
    assert_eq!(
        field(&snapshot, "CBM_DISABLE_LSP_CROSS", "pendingRestart"),
        true
    );
    assert_eq!(fixture.apply(r#"{"CBM_WORKERS":null}"#), 200);
    // A restarted process reads the inherited values again.
    assert!(fixture.init());
    assert_eq!(fixture.resolve("CBM_WORKERS"), None);
    assert_eq!(fixture.resolve("CBM_DISABLE_LSP_CROSS"), None);
    let snapshot = fixture.snapshot();
    assert_eq!(field(&snapshot, "CBM_WORKERS", "effective"), "2");
    assert_eq!(
        field(&snapshot, "CBM_DISABLE_LSP_CROSS", "effective"),
        "true"
    );
}

#[test]
fn saved_booleans_resolve_to_presence_flags() {
    let mut fixture = Fixture::new();
    assert_eq!(
        fixture.apply(
            r#"{"CBM_PROFILE":"true","CBM_MEM_STATS":"false","CBM_DISABLE_LSP_CROSS":"true"}"#
        ),
        200
    );
    assert!(fixture.init());
    assert_eq!(fixture.resolve("CBM_PROFILE"), Some(Some("1")));
    assert_eq!(fixture.resolve("CBM_MEM_STATS"), Some(Some("0")));
    assert_eq!(fixture.resolve("CBM_DISABLE_LSP_CROSS"), Some(Some("1")));
}

// C test runtime_settings_cli_revision_and_ui_last_writer.
#[test]
fn cli_revision_and_ui_last_writer() {
    let mut fixture = Fixture::new();
    fixture.host.legacy.set(UiConfig {
        enabled: false,
        port: 8111,
    });
    assert!(fixture.init());
    assert_eq!(
        fixture.apply(
            r#"{"ui_enabled":"true","ui_port":"8222","auto_index":"true"}"#
        ),
        200
    );
    assert_eq!(
        fixture.ui(),
        UiConfig {
            enabled: true,
            port: 8222
        }
    );
    let old_revision = fixture.revision();
    let store = ConfigStore::open(fixture.cache()).unwrap();
    store.set(b"auto_index", b"false").unwrap();
    drop(store);
    assert_ne!(fixture.revision(), old_revision);
    assert!(fixture.save_ui(false, 8333));
    assert_eq!(
        fixture.ui(),
        UiConfig {
            enabled: false,
            port: 8333
        }
    );
    assert_eq!(fixture.apply(r#"{"ui_enabled":null,"ui_port":null}"#), 200);
    assert_eq!(
        fixture.ui(),
        UiConfig {
            enabled: false,
            port: 8111
        }
    );
    assert!(!fixture.save_ui(true, 0));
    assert!(!fixture.save_ui(true, 65536));
}

// C test runtime_settings_sql_failure_rolls_back_whole_batch.
#[test]
fn sql_failure_rolls_back_whole_batch() {
    let fixture = Fixture::new();
    fixture.snapshot();
    fixture
        .db()
        .execute_batch(
            "CREATE TRIGGER reject_workers BEFORE INSERT ON runtime_settings WHEN \
             NEW.key='CBM_WORKERS' BEGIN SELECT RAISE(ABORT,'test write failure'); END",
        )
        .unwrap();
    assert_eq!(
        fixture.apply(r#"{"auto_index":"true","CBM_WORKERS":"3"}"#),
        500
    );
    let snapshot = fixture.snapshot();
    assert_eq!(field(&snapshot, "auto_index", "value"), "false");
    assert_eq!(snapshot["revision"], "0");
}

// C test runtime_settings_canonical_alias_and_actual_listener.
#[test]
fn canonical_alias_and_actual_listener() {
    let mut fixture = Fixture::new();
    let alias = fixture.cache().join(".");
    assert_eq!(fixture.apply_at(&alias, r#"{"CBM_WORKERS":"4"}"#), 200);
    assert!(fixture.init_at(&alias));
    assert_eq!(fixture.process.as_ref().unwrap().cache(), fixture.cache());
    assert_eq!(
        fixture.apply(r#"{"CBM_WORKERS":"8","ui_port":"9768"}"#),
        200
    );
    fixture.http_port = 9768;
    for snapshot in [fixture.snapshot(), fixture.snapshot_at(&alias)] {
        assert_eq!(field(&snapshot, "CBM_WORKERS", "effective"), "4");
        assert_eq!(field(&snapshot, "CBM_WORKERS", "pendingRestart"), true);
        assert_eq!(field(&snapshot, "ui_port", "effective"), "9768");
        assert_eq!(field(&snapshot, "ui_port", "pendingRestart"), false);
        assert_eq!(field(&snapshot, "ui_enabled", "effective"), "true");
    }
    // Another cache directory is not this process's.
    let other = TestDir::new("settings-other");
    let snapshot = fixture.snapshot_at(other.path());
    assert_eq!(field(&snapshot, "ui_port", "effective"), "9749");
}

// C test runtime_settings_inherited_clamps_and_unbuilt_features.
#[test]
fn inherited_clamps_and_unbuilt_features() {
    let fixture = Fixture::new();
    fixture.setenv("CBM_STARTUP_TIMEOUT_MS", "2");
    fixture.setenv("CBM_SQLITE_MMAP_SIZE", "-1");
    fixture.setenv("CBM_HOOK_DEADLINE_MS", "1");
    let snapshot = fixture.snapshot();
    assert_eq!(field(&snapshot, "CBM_STARTUP_TIMEOUT_MS", "value"), "1000");
    assert_eq!(field(&snapshot, "CBM_SQLITE_MMAP_SIZE", "value"), "0");
    assert_eq!(field(&snapshot, "CBM_HOOK_DEADLINE_MS", "value"), "50");
    assert_eq!(field(&snapshot, "CBM_MEM_PROFILE", "editable"), false);
    assert_eq!(field(&snapshot, "CBM_MEM_PROFILE_MIN", "editable"), false);
}

#[test]
fn inherited_values_follow_each_legacy_reader() {
    let fixture = Fixture::new();
    let value = |key: &'static str, inherited: &'static str| {
        fixture.setenv(key, inherited);
        let snapshot = fixture.snapshot();
        assert_eq!(field(&snapshot, key, "source"), "environment");
        field(&snapshot, key, "value").as_str().unwrap().to_owned()
    };
    for (key, inherited, expected) in [
        ("CBM_STARTUP_TIMEOUT_MS", "999999999", "600000"),
        ("CBM_STARTUP_TIMEOUT_MS", "0", "0"),
        ("CBM_STARTUP_TIMEOUT_MS", " 5000", "5000"),
        ("CBM_STARTUP_TIMEOUT_MS", "5s", "5s"),
        (
            "CBM_SQLITE_MMAP_SIZE",
            "99999999999999999999",
            "9223372036854775807",
        ),
        ("CBM_HOOK_DEADLINE_MS", "99999", "10000"),
        ("CBM_HOOK_DEADLINE_MS", " 100", " 100"),
        (
            "CBM_HOOK_DEADLINE_MS",
            "99999999999999999999",
            "99999999999999999999",
        ),
        ("CBM_DISABLE_LSP_CROSS", "0", "true"),
        ("CBM_PROFILE", "", "false"),
        ("CBM_PROFILE", "0", "false"),
        ("CBM_PROFILE", "yes", "true"),
        ("CBM_DIAGNOSTICS", "true", "true"),
        ("CBM_DIAGNOSTICS", "yes", "false"),
        ("CBM_MI_THREAD_DONE", "", "true"),
        ("CBM_MI_THREAD_DONE", "0", "false"),
        ("CBM_MEM_STATS", "1", "true"),
        ("CBM_MEM_STATS", "true", "false"),
        ("CBM_LOG_LEVEL", "WARN", "warn"),
        ("CBM_LOG_LEVEL", "3", "error"),
        ("CBM_LOG_LEVEL", "Loud", "Loud"),
        ("CBM_LOG_FORMAT", "JSON", "json"),
        ("CBM_CACHE_DIR", "/Some/Where", "/Some/Where"),
    ] {
        assert_eq!(value(key, inherited), expected, "{key}={inherited}");
    }
}

// C test runtime_settings_preserves_unknown_inherited_values_and_reset.
#[test]
fn preserves_unknown_inherited_values_and_reset() {
    let mut fixture = Fixture::new();
    fixture.setenv("CBM_WORKERS", "3junk");
    fixture.setenv("CBM_TS_TYPE_BUDGET", "-1");
    assert!(fixture.init());
    let snapshot = fixture.snapshot();
    assert_eq!(field(&snapshot, "CBM_WORKERS", "value"), "3junk");
    assert_eq!(field(&snapshot, "CBM_WORKERS", "effective"), "3junk");
    assert_eq!(field(&snapshot, "CBM_WORKERS", "source"), "environment");
    assert_eq!(field(&snapshot, "CBM_WORKERS", "effectiveKnown"), false);
    assert_eq!(field(&snapshot, "CBM_WORKERS", "pendingRestart"), false);
    assert_eq!(field(&snapshot, "CBM_TS_TYPE_BUDGET", "value"), "-1");
    assert_eq!(
        field(&snapshot, "CBM_TS_TYPE_BUDGET", "effectiveKnown"),
        false
    );
    // The legacy reader still sees the inherited value.
    assert_eq!(fixture.resolve("CBM_WORKERS"), None);

    assert_eq!(fixture.apply(r#"{"CBM_WORKERS":"5"}"#), 200);
    let snapshot = fixture.snapshot();
    assert_eq!(field(&snapshot, "CBM_WORKERS", "value"), "5");
    assert_eq!(field(&snapshot, "CBM_WORKERS", "override"), "5");
    assert_eq!(field(&snapshot, "CBM_WORKERS", "source"), "saved override");
    assert_eq!(field(&snapshot, "CBM_WORKERS", "effective"), "3junk");
    assert_eq!(field(&snapshot, "CBM_WORKERS", "effectiveKnown"), false);
    assert_eq!(field(&snapshot, "CBM_WORKERS", "pendingRestart"), true);
    assert_eq!(fixture.apply(r#"{"CBM_WORKERS":null}"#), 200);
    let snapshot = fixture.snapshot();
    assert_eq!(field(&snapshot, "CBM_WORKERS", "value"), "3junk");
    assert_eq!(field(&snapshot, "CBM_WORKERS", "source"), "environment");
    assert_eq!(field(&snapshot, "CBM_WORKERS", "effectiveKnown"), false);
    assert_eq!(field(&snapshot, "CBM_WORKERS", "pendingRestart"), false);

    assert_eq!(fixture.apply(r#"{"CBM_WORKERS":"5"}"#), 200);
    assert!(fixture.init());
    let snapshot = fixture.snapshot();
    assert_eq!(field(&snapshot, "CBM_WORKERS", "effective"), "5");
    assert_eq!(field(&snapshot, "CBM_WORKERS", "effectiveKnown"), true);
    assert_eq!(field(&snapshot, "CBM_WORKERS", "pendingRestart"), false);
    assert_eq!(fixture.resolve("CBM_WORKERS"), Some(Some("5")));
}

#[test]
fn the_running_process_reports_its_log_settings() {
    let mut fixture = Fixture::new();
    fixture.host.log_level = 3;
    fixture.host.log_json = true;
    let snapshot = fixture.snapshot();
    assert_eq!(field(&snapshot, "CBM_LOG_LEVEL", "effective"), "info");
    assert_eq!(field(&snapshot, "CBM_LOG_FORMAT", "effective"), "text");
    assert!(fixture.init());
    let snapshot = fixture.snapshot();
    assert_eq!(field(&snapshot, "CBM_LOG_LEVEL", "effective"), "error");
    assert_eq!(field(&snapshot, "CBM_LOG_LEVEL", "pendingRestart"), false);
    assert_eq!(field(&snapshot, "CBM_LOG_FORMAT", "effective"), "json");
}

#[test]
fn saved_config_booleans_accept_the_cli_spellings() {
    let fixture = Fixture::new();
    let store = ConfigStore::open(fixture.cache()).unwrap();
    store.set(b"auto_index", b"on").unwrap();
    store.set(b"auto_watch", b"0").unwrap();
    store.set(b"watcher_enabled", b"maybe").unwrap();
    let snapshot = fixture.snapshot();
    assert_eq!(field(&snapshot, "auto_index", "value"), "true");
    assert_eq!(field(&snapshot, "auto_index", "source"), "config");
    assert_eq!(field(&snapshot, "auto_watch", "override"), "false");
    assert_eq!(field(&snapshot, "watcher_enabled", "value"), "true");
    assert_eq!(field(&snapshot, "watcher_enabled", "source"), "default");
}

/// A second connection holds `_config.db`'s lock, as another process
/// mid-commit would, while `run` executes. The log sink commits the holder
/// the moment the waiter logs `config_db.busy_wait`, so the wait is observed
/// as an event, single-threaded and without a duration. A call that fails on
/// the lock instead never logs, so the holder stays held through it and the
/// call reports the failure. Returns the result and the number of waits.
fn while_locked<T>(fixture: &Fixture, run: impl FnOnce() -> T) -> (T, u32) {
    let holder = Rc::new(fixture.db());
    holder.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let waits = Rc::new(Cell::new(0));
    let (sink_holder, sink_waits) = (holder.clone(), waits.clone());
    log::SINK.with(|sink| {
        *sink.borrow_mut() = Some(Box::new(move |event| {
            if event == "config_db.busy_wait" {
                sink_waits.set(sink_waits.get() + 1);
                sink_holder.execute_batch("COMMIT").unwrap();
            }
        }));
    });
    let result = run();
    log::SINK.with(|sink| sink.borrow_mut().take());
    if !holder.is_autocommit() {
        holder.execute_batch("COMMIT").unwrap();
    }
    (result, waits.get())
}

// C test runtime_settings_startup_waits_out_a_committing_writer: a daemon
// committing _config.db made an unrelated CLI start exit with "could not
// load saved runtime settings".
#[test]
fn startup_waits_out_a_committing_writer() {
    let mut fixture = Fixture::new();
    assert_eq!(fixture.apply(r#"{"CBM_WORKERS":"4"}"#), 200);
    let canonical = fixture.cache().to_owned();
    let (process, waits) =
        while_locked(&fixture, || Process::load(&fixture.host, canonical));
    assert_eq!(waits, 1);
    fixture.process = process;
    assert_eq!(fixture.resolve("CBM_WORKERS"), Some(Some("4")));
}

// C test runtime_settings_ui_save_and_load_wait_out_a_committing_writer: a
// concurrent commit failed the save at once and made the load silently
// return the legacy defaults instead of the saved port.
#[test]
fn ui_save_and_load_wait_out_a_committing_writer() {
    let mut fixture = Fixture::new();
    assert!(fixture.init());
    assert!(fixture.save_ui(true, 8222));
    let (saved, save_waits) =
        while_locked(&fixture, || fixture.save_ui(true, 8333));
    assert!(saved);
    assert!(save_waits >= 1);
    let (loaded, load_waits) = while_locked(&fixture, || fixture.ui());
    assert_eq!(load_waits, 1);
    assert_eq!(
        loaded,
        UiConfig {
            enabled: true,
            port: 8333
        }
    );
}

// C test runtime_settings_unchanged_ui_save_does_not_rewrite: every `daemon
// start` on a UI build saved the same two values; the upsert still updated
// the rows, fired the revision trigger and committed.
#[test]
fn unchanged_ui_save_does_not_rewrite() {
    let mut fixture = Fixture::new();
    assert!(fixture.init());
    assert!(fixture.save_ui(true, 8222));
    let first: u64 = fixture.revision().parse().unwrap();
    assert!(first > 0);
    assert!(fixture.save_ui(true, 8222));
    assert!(fixture.save_ui(true, 8222));
    assert_eq!(fixture.revision(), first.to_string());
    assert!(fixture.save_ui(true, 8223));
    assert_eq!(fixture.revision(), (first + 1).to_string());
}

fn journal_is_hot(path: &Path) -> bool {
    const MAGIC: [u8; 8] = [0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7];
    let header = fs::read(path).unwrap();
    let records = u32::from_be_bytes(header[8..12].try_into().unwrap());
    header[..8] == MAGIC && records > 0
}

/// Leaves `_config.db` with a hot rollback journal, as a process killed
/// mid-write does: copy the database and its journal while a spilled write
/// transaction is open, roll the transaction back, then put the copies back.
/// The journal is checked to be hot (SQLite's magic and a nonzero record
/// count), so the tests cannot pass on a journal that was never hot.
fn leave_hot_journal(fixture: &Fixture, update_sql: &str) {
    let db_path = fixture.cache().join("_config.db");
    let journal_path = fixture.cache().join("_config.db-journal");
    let db_copy = fixture.cache().join("snapshot.db");
    let journal_copy = fixture.cache().join("snapshot.journal");
    let writer = fixture.db();
    writer
        .execute_batch(
            "PRAGMA cache_size=1; BEGIN IMMEDIATE; CREATE TABLE spill(x BLOB)",
        )
        .unwrap();
    writer.execute_batch(update_sql).unwrap();
    for _ in 0..64 {
        writer
            .execute_batch("INSERT INTO spill VALUES(randomblob(8192))")
            .unwrap();
    }
    fs::copy(&db_path, &db_copy).unwrap();
    fs::copy(&journal_path, &journal_copy).unwrap();
    writer.execute_batch("ROLLBACK").unwrap();
    drop(writer);
    assert!(journal_is_hot(&journal_copy));
    fs::rename(&db_copy, &db_path).unwrap();
    fs::rename(&journal_copy, &journal_path).unwrap();
}

// C test runtime_settings_startup_recovers_a_hot_journal: the hot journal
// made every later start fail, permanently, because a read-only connection
// cannot roll it back.
#[test]
fn startup_recovers_a_hot_journal() {
    let mut fixture = Fixture::new();
    assert_eq!(fixture.apply(r#"{"CBM_WORKERS":"4"}"#), 200);
    leave_hot_journal(
        &fixture,
        "UPDATE runtime_settings SET value='9' WHERE key='CBM_WORKERS'",
    );
    let events = Rc::new(RefCell::new(Vec::new()));
    let seen = events.clone();
    log::SINK.with(|sink| {
        *sink.borrow_mut() = Some(Box::new(move |event| {
            seen.borrow_mut().push(event.to_owned())
        }));
    });
    let initialized = fixture.init();
    log::SINK.with(|sink| sink.borrow_mut().take());
    assert!(initialized);
    assert_eq!(*events.borrow(), ["config_db.hot_journal_recovered"]);
    assert_eq!(fixture.resolve("CBM_WORKERS"), Some(Some("4")));
    assert!(!fixture.cache().join("_config.db-journal").exists());
}

// C test runtime_settings_ui_load_recovers_a_hot_journal: the same journal
// made the UI load silently fall back to the legacy defaults.
#[test]
fn ui_load_recovers_a_hot_journal() {
    let mut fixture = Fixture::new();
    assert!(fixture.init());
    assert!(fixture.save_ui(true, 8222));
    leave_hot_journal(
        &fixture,
        "UPDATE runtime_settings SET value='9999' WHERE key='ui_port'",
    );
    assert_eq!(
        fixture.ui(),
        UiConfig {
            enabled: true,
            port: 8222
        }
    );
}

#[test]
fn storage_that_cannot_open_is_reported() {
    let fixture = Fixture::new();
    let file = fixture.cache().join("file");
    fs::write(&file, b"").unwrap();
    assert!(get_json(&fixture.runtime(), &file).is_none());
    assert!(get_json(&fixture.runtime(), Path::new("")).is_none());
    let body = br#"{"revision":"0","changes":{"auto_index":"true"}}"#;
    assert_eq!(
        apply_json(&fixture.runtime(), &file, Some(body)),
        (
            500,
            Some(r#"{"error":"Configuration storage unavailable."}"#.to_owned())
        )
    );
    // A missing cache has no saved settings to load.
    let mut config = UiConfig {
        enabled: true,
        port: 1234,
    };
    load_ui(&fixture.host, &fixture.cache().join("missing"), &mut config);
    assert_eq!(
        config,
        UiConfig {
            enabled: true,
            port: 1234
        }
    );
}
