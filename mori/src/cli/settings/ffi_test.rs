//! Tests of the C ABI. They run only with the C program linked.

use std::sync::mpsc;
use std::thread;

use serde_json::Value;

use super::*;
use crate::settings::test_dir::TestDir;

unsafe extern "C" {
    fn cbm_free(class: c_int, block: *mut c_void);
    fn cbm_runtime_getenv(name: *const c_char) -> *const c_char;
    fn cbm_safe_getenv(
        name: *const c_char,
        buffer: *mut c_char,
        size: usize,
        fallback: *const c_char,
    ) -> *const c_char;
}

fn c_dir(dir: &TestDir) -> CString {
    c_path(dir.path()).unwrap()
}

fn open(dir: &TestDir) -> *mut Config {
    // SAFETY: the path is a C string.
    let config = unsafe { cbm_config_open(c_dir(dir).as_ptr()) };
    assert!(!config.is_null());
    config
}

/// Takes a JSON result of the ABI and releases it as C callers do.
fn take_json(json: *mut c_char) -> Value {
    assert!(!json.is_null());
    // SAFETY: the ABI returned a C string that cbm_free releases.
    unsafe {
        let value = serde_json::from_slice(CStr::from_ptr(json).to_bytes());
        cbm_free(MEM_CLASS_OTHER, json.cast());
        value.unwrap()
    }
}

fn apply(dir: &TestDir, changes: &str) -> c_int {
    let cache = c_dir(dir);
    // SAFETY: the arguments are live C strings and a writable status.
    unsafe {
        let before = take_json(cbm_runtime_settings_get_json(cache.as_ptr()));
        let body = format!(
            r#"{{"revision":{},"changes":{changes}}}"#,
            before["revision"]
        );
        let mut status = 0;
        take_json(cbm_runtime_settings_apply_json(
            cache.as_ptr(),
            body.as_ptr().cast(),
            body.len(),
            &mut status,
        ));
        status
    }
}

#[test]
fn config_abi_round_trip() {
    let dir = TestDir::new("abi");
    let config = open(&dir);
    let fallback = c"fallback";
    let mut flag = false;
    // SAFETY: `config` is open until the close below; the other arguments
    // are C strings, writable locals or NULL.
    unsafe {
        assert_eq!(
            cbm_config_get(config, c"foo".as_ptr(), fallback.as_ptr()),
            fallback.as_ptr()
        );
        assert!(cbm_config_get(config, c"foo".as_ptr(), ptr::null()).is_null());
        assert_eq!(cbm_config_set(config, c"foo".as_ptr(), c"bar".as_ptr()), 0);
        let value = cbm_config_get(config, c"foo".as_ptr(), fallback.as_ptr());
        assert_eq!(CStr::from_ptr(value), c"bar");
        assert_eq!(cbm_config_set(config, c"n".as_ptr(), c"20000".as_ptr()), 0);
        assert_eq!(cbm_config_get_int(config, c"n".as_ptr(), 5), 20000);
        assert_eq!(cbm_config_get_int(config, c"foo".as_ptr(), 5), 5);
        assert_eq!(cbm_config_set(config, c"b".as_ptr(), c"on".as_ptr()), 0);
        assert!(cbm_config_get_bool(config, c"b".as_ptr(), false));
        assert!(cbm_config_get_bool_set(config, c"b".as_ptr(), &mut flag));
        assert!(flag);
        assert!(cbm_config_get_bool_set(
            config,
            c"b".as_ptr(),
            ptr::null_mut()
        ));
        assert!(!cbm_config_get_bool_set(config, c"foo".as_ptr(), &mut flag));
        assert!(flag);
        assert_eq!(cbm_config_delete(config, c"foo".as_ptr()), 0);
        assert!(cbm_config_get(config, c"foo".as_ptr(), ptr::null()).is_null());

        // NULL arguments take the documented defaults and error codes.
        assert_eq!(cbm_config_set(config, c"k".as_ptr(), ptr::null()), CLI_ERR);
        assert_eq!(cbm_config_set(config, ptr::null(), c"v".as_ptr()), CLI_ERR);
        assert_eq!(cbm_config_delete(ptr::null_mut(), c"k".as_ptr()), CLI_ERR);
        assert!(cbm_config_open(ptr::null()).is_null());
        assert_eq!(
            cbm_config_get(ptr::null_mut(), c"k".as_ptr(), fallback.as_ptr()),
            fallback.as_ptr()
        );
        assert!(cbm_config_get_bool(ptr::null_mut(), c"k".as_ptr(), true));
        assert_eq!(cbm_config_get_int(ptr::null_mut(), c"k".as_ptr(), 7), 7);
        assert!(cbm_config_watcher_enabled(ptr::null_mut()));
        assert!(!cbm_config_watch_non_git(ptr::null_mut()));
        assert!(cbm_config_watcher_enabled(config));
        assert!(!cbm_config_watch_non_git(config));
        cbm_config_close(ptr::null_mut());
        cbm_config_close(config);
    }
    assert!(dir.path().join("_config.db").is_file());
}

// C test cli_config_get_result_storage_is_per_thread: one daemon-owned store
// is shared across concurrent session threads. A later read in one thread
// must not overwrite a borrowed result another thread is still consuming.
#[test]
fn config_get_result_storage_is_per_thread() {
    let dir = TestDir::new("abi-thread");
    let config = open(&dir) as usize;
    // SAFETY: `config` stays open until both threads have finished, and
    // each borrowed result is read on the thread that owns its buffer.
    unsafe {
        let store = config as *mut Config;
        cbm_config_set(store, c"first".as_ptr(), c"alpha".as_ptr());
        cbm_config_set(store, c"second".as_ptr(), c"beta".as_ptr());
        let (first_read, wait_first) = mpsc::channel();
        let (second_read, wait_second) = mpsc::channel();
        let (first, second) = thread::scope(|scope| {
            let first = scope.spawn(move || {
                let value = cbm_config_get(
                    config as *mut Config,
                    c"first".as_ptr(),
                    ptr::null(),
                );
                first_read.send(()).unwrap();
                wait_second.recv().unwrap();
                (value as usize, CStr::from_ptr(value).to_owned())
            });
            let second = scope.spawn(move || {
                wait_first.recv().unwrap();
                let value = cbm_config_get(
                    config as *mut Config,
                    c"second".as_ptr(),
                    ptr::null(),
                );
                let read = (value as usize, CStr::from_ptr(value).to_owned());
                second_read.send(()).unwrap();
                read
            });
            (first.join().unwrap(), second.join().unwrap())
        });
        cbm_config_close(store);
        assert_ne!(first.0, second.0);
        assert_eq!(first.1.as_c_str(), c"alpha");
        assert_eq!(second.1.as_c_str(), c"beta");
    }
}

#[test]
fn index_policy_loads_defaults_and_rejects_stored_garbage() {
    let dir = TestDir::new("abi-policy");
    let config = open(&dir);
    let mut policy = IndexPolicy::default();
    let mut error = [0x7f as c_char; 64];
    // SAFETY: `config` is open, `policy` mirrors the C struct, and `error`
    // has the stated size.
    unsafe {
        let policy = (&raw mut policy).cast::<c_void>();
        assert!(cbm_config_load_index_policy(
            config,
            policy,
            error.as_mut_ptr(),
            error.len()
        ));
        assert!(!cbm_config_load_index_policy(
            ptr::null_mut(),
            policy,
            error.as_mut_ptr(),
            16
        ));
        // snprintf's truncation: 15 bytes and a NUL.
        assert_eq!(CStr::from_ptr(error.as_ptr()), c"index resource ");
        assert!(!cbm_config_load_index_policy(
            config,
            ptr::null_mut(),
            ptr::null_mut(),
            0
        ));
        cbm_config_set(config, c"index_max_files".as_ptr(), c"many".as_ptr());
        assert!(!cbm_config_load_index_policy(
            config,
            policy,
            error.as_mut_ptr(),
            error.len()
        ));
        assert_ne!(error[0], 0);
        cbm_config_close(config);
    }
    assert_eq!(
        check_index_policy(c"index_max_files", c"many").map(|r| r.is_ok()),
        Some(false)
    );
    assert_eq!(
        check_index_policy(c"index_max_files", c"off").map(|r| r.is_ok()),
        Some(true)
    );
    assert!(check_index_policy(c"auto_index", c"many").is_none());
}

// The parts of the C runtime_settings suite that need the C program: JSON
// results are released with cbm_free, and saved overrides reach the C
// readers of the environment through the resolver.
#[test]
fn runtime_settings_abi_and_environment_resolver() {
    let dir = TestDir::new("abi-settings");
    let cache = c_dir(&dir);
    let mut status = 0;
    // SAFETY: the arguments are live C strings, writable locals or NULL.
    // This is the only test that initializes the process settings.
    unsafe {
        assert!(cbm_runtime_settings_get_json(ptr::null()).is_null());
        let failure = take_json(cbm_runtime_settings_apply_json(
            cache.as_ptr(),
            c"{}".as_ptr(),
            2,
            &mut status,
        ));
        assert_eq!(status, 400);
        assert!(failure["error"].is_string());
        let failure = take_json(cbm_runtime_settings_apply_json(
            cache.as_ptr(),
            ptr::null(),
            0,
            ptr::null_mut(),
        ));
        assert_eq!(failure["error"], "Invalid configuration request.");
        assert_eq!(
            apply(
                &dir,
                r#"{"CBM_UI_LOG_ROTATE_BYTES":"4096","CBM_DISABLE_LSP_CROSS":"false"}"#
            ),
            200
        );

        assert!(!cbm_runtime_settings_initialized());
        assert!(!cbm_runtime_settings_init(ptr::null()));
        assert!(cbm_runtime_settings_init(cache.as_ptr()));
        assert!(cbm_runtime_settings_initialized());
        let rotate = cbm_runtime_getenv(c"CBM_UI_LOG_ROTATE_BYTES".as_ptr());
        let mut buffer = [0 as c_char; 64];
        let masked = cbm_safe_getenv(
            c"CBM_DISABLE_LSP_CROSS".as_ptr(),
            buffer.as_mut_ptr(),
            buffer.len(),
            ptr::null(),
        );
        // The same cache under another spelling is this process's cache;
        // a different one is not.
        let alias = CString::new(format!("{}/.", dir.path().display())).unwrap();
        let same = cbm_runtime_settings_init(alias.as_ptr());
        let other = TestDir::new("abi-other");
        let different = cbm_runtime_settings_init(c_dir(&other).as_ptr());
        cbm_runtime_settings_note_http_port(9768);
        let snapshot = take_json(cbm_runtime_settings_get_json(cache.as_ptr()));
        let rotate = arg(rotate).map(CStr::to_owned);
        reset_for_tests();

        assert_eq!(rotate.as_deref(), Some(c"4096"));
        assert!(masked.is_null());
        assert!(same);
        assert!(!different);
        assert!(!cbm_runtime_settings_initialized());
        let port = snapshot["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["key"] == "ui_port")
            .unwrap();
        assert_eq!(port["effective"], "9768");
    }
}
