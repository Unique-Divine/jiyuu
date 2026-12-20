use std::ffi::c_long;

use super::*;
use crate::settings::test_dir::TestDir;

fn open(dir: &TestDir) -> ConfigStore {
    ConfigStore::open(dir.path()).unwrap()
}

fn get(store: &ConfigStore, key: &str) -> Option<String> {
    store
        .get(key.as_bytes())
        .map(|value| String::from_utf8(value).unwrap())
}

fn listed(key: &CStr) -> bool {
    KEYS.iter().any(|listed| listed.name == key)
}

// C test cli_config_open_close.
#[test]
fn open_creates_the_database() {
    let dir = TestDir::new("cfg");
    drop(open(&dir));
    assert!(dir.path().join("_config.db").is_file());
    assert!(ConfigStore::open(&dir.path().join("missing")).is_none());
}

// C tests cli_config_get_set and cli_config_delete.
#[test]
fn set_get_overwrite_and_delete() {
    let dir = TestDir::new("cfg");
    let store = open(&dir);
    assert_eq!(get(&store, "foo"), None);
    store.set(b"foo", b"bar").unwrap();
    assert_eq!(get(&store, "foo").as_deref(), Some("bar"));
    store.set(b"foo", b"baz").unwrap();
    assert_eq!(get(&store, "foo").as_deref(), Some("baz"));
    store.delete(b"foo").unwrap();
    assert_eq!(get(&store, "foo"), None);
    // Deleting an absent key succeeds, as the C statement did.
    store.delete(b"foo").unwrap();
}

#[test]
fn get_returns_what_the_c_result_buffer_held() {
    let dir = TestDir::new("cfg");
    let store = open(&dir);
    store.set(b"long", &[b'x'; 5000]).unwrap();
    assert_eq!(store.get(b"long").unwrap().len(), 4095);
    store.set(b"bytes", b"\xff\xfe").unwrap();
    assert_eq!(store.get(b"bytes").unwrap(), b"\xff\xfe");
    store
        .db
        .execute_batch(
            "INSERT INTO config VALUES('null', NULL);
             INSERT INTO config VALUES('nul', 'ab' || char(0) || 'cd');",
        )
        .unwrap();
    assert_eq!(store.get(b"null"), None);
    assert_eq!(store.get(b"nul").unwrap(), b"ab");
}

// C test cli_config_get_bool.
#[test]
fn get_bool_accepts_the_three_spellings() {
    let dir = TestDir::new("cfg");
    let store = open(&dir);
    assert!(!store.get_bool(b"auto_index", false));
    assert!(store.get_bool(b"auto_index", true));
    for value in ["true", "1", "on"] {
        store.set(b"key", value.as_bytes()).unwrap();
        assert!(store.get_bool(b"key", false));
        assert_eq!(store.get_bool_set(b"key"), Some(true));
    }
    for value in ["false", "0", "off"] {
        store.set(b"key", value.as_bytes()).unwrap();
        assert!(!store.get_bool(b"key", true));
        assert_eq!(store.get_bool_set(b"key"), Some(false));
    }
    store.set(b"key", b"yes").unwrap();
    assert_eq!(store.get_bool_set(b"key"), None);
    assert!(store.get_bool(b"key", true));
    assert_eq!(store.get_bool_set(b"unset"), None);
}

// C test cli_config_get_int.
#[test]
fn get_int_falls_back_on_anything_but_a_whole_number() {
    let dir = TestDir::new("cfg");
    let store = open(&dir);
    assert_eq!(store.get_int(b"limit", 50000), 50000);
    store.set(b"limit", b"20000").unwrap();
    assert_eq!(store.get_int(b"limit", 50000), 20000);
    for value in ["abc", "", "12x", "-"] {
        store.set(b"limit", value.as_bytes()).unwrap();
        assert_eq!(store.get_int(b"limit", 50000), 50000);
    }
    store.set(b"limit", b" -7").unwrap();
    assert_eq!(store.get_int(b"limit", 50000), -7);
}

#[test]
fn strtol_matches_c() {
    assert_eq!(strtol(b"42"), Some(42));
    assert_eq!(strtol(b"\t +42"), Some(42));
    assert_eq!(strtol(b"-0"), Some(0));
    assert_eq!(strtol(b"42 "), None);
    assert_eq!(strtol(b"+"), None);
    assert_eq!(strtol(b"99999999999999999999999"), Some(c_long::MAX));
    assert_eq!(strtol(b"-99999999999999999999999"), Some(c_long::MIN));
    assert_eq!(strtoll(b"12abc", i64::MIN, i64::MAX), (12, 2, false));
    assert_eq!(strtoll(b"abc", i64::MIN, i64::MAX), (0, 0, false));
    assert_eq!(
        strtoll(b"9223372036854775808", i64::MIN, i64::MAX),
        (i64::MAX, 19, true)
    );
    assert_eq!(
        strtoll(b"-9223372036854775808", i64::MIN, i64::MAX),
        (i64::MIN, 20, false)
    );
}

// C test cli_config_persists.
#[test]
fn values_survive_close_and_reopen() {
    let dir = TestDir::new("cfg");
    open(&dir).set(b"auto_index", b"true").unwrap();
    assert!(open(&dir).get_bool(b"auto_index", false));
}

// C test cli_config_watcher_enabled_default_and_persist (#335): the watcher
// is on by default and the persisted `watcher_enabled` key turns it off.
#[test]
fn watcher_enabled_defaults_on_and_persists() {
    let dir = TestDir::new("cfg");
    // A store that failed to open must never silently disable the watcher.
    assert!(watcher_enabled(None));
    let store = open(&dir);
    assert!(watcher_enabled(Some(&store)));
    for value in ["false", "0", "off"] {
        store.set(b"watcher_enabled", value.as_bytes()).unwrap();
        assert!(!watcher_enabled(Some(&store)));
    }
    for value in ["on", "1"] {
        store.set(b"watcher_enabled", value.as_bytes()).unwrap();
        assert!(watcher_enabled(Some(&store)));
    }
    store.set(b"watcher_enabled", b"false").unwrap();
    drop(store);
    assert!(!watcher_enabled(Some(&open(&dir))));
}

// C test cli_config_watch_non_git_default_off_and_listed_issue1948.
#[test]
fn watch_non_git_defaults_off_and_is_listed() {
    let dir = TestDir::new("cfg-ng");
    assert!(!watch_non_git(None));
    let store = open(&dir);
    assert!(!watch_non_git(Some(&store)));
    store.set(b"watch_non_git", b"true").unwrap();
    assert!(watch_non_git(Some(&store)));
    drop(store);
    let store = open(&dir);
    assert!(watch_non_git(Some(&store)));
    store.set(b"watch_non_git", b"false").unwrap();
    assert!(!watch_non_git(Some(&store)));
    assert!(listed(WATCH_NON_GIT));
}

// C tests cli_ui_config_keys_are_discoverable_and_settable_issue1558 and
// cli_ignore_worktrees_config_key_is_discoverable: `config list` and
// `config set` both walk the table, so a key missing there is a key the
// user can neither find nor change.
#[test]
fn every_named_key_is_listed_once() {
    for key in [
        AUTO_INDEX,
        AUTO_INDEX_LIMIT,
        AUTO_WATCH,
        IGNORE_WORKTREES,
        DOC_CANDIDATES,
        INSTALL_HOOKS,
        UI_LANG,
        WATCHER_ENABLED,
        WATCH_NON_GIT,
        UI_ENABLED,
        UI_PORT,
    ] {
        assert_eq!(KEYS.iter().filter(|k| k.name == key).count(), 1);
    }
}

#[test]
fn open_waits_out_a_committing_writer() {
    let dir = TestDir::new("cfg-busy");
    drop(open(&dir));
    let holder = std::rc::Rc::new(
        Connection::open(dir.path().join("_config.db")).unwrap(),
    );
    holder.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let waits = std::rc::Rc::new(std::cell::Cell::new(0));
    let (sink_holder, sink_waits) = (holder.clone(), waits.clone());
    log::SINK.with(|sink| {
        *sink.borrow_mut() = Some(Box::new(move |event| {
            if event == "config_db.busy_wait" {
                sink_waits.set(sink_waits.get() + 1);
                sink_holder.execute_batch("COMMIT").unwrap();
            }
        }));
    });
    let store = ConfigStore::open(dir.path());
    let stored = store.as_ref().map(|store| store.set(b"key", b"value"));
    log::SINK.with(|sink| sink.borrow_mut().take());
    assert!(matches!(stored, Some(Ok(()))));
    assert_eq!(waits.get(), 1);
}
