use super::*;
use crate::store_fixture::isolated_store_test;
fn load() -> UiConfig {
    let mut cfg = UiConfig {
        enabled: true,
        port: 1234,
    };
    // SAFETY: The output is writable through load.
    unsafe { cbm_ui_config_load(&mut cfg) };
    cfg
}
fn save(enabled: bool, port: i32) {
    // SAFETY: The config lives through the save.
    assert!(unsafe { cbm_ui_config_save(&UiConfig { enabled, port }) });
}
fn path() -> PathBuf {
    let mut path = [0; 1024];
    // SAFETY: The path function NUL terminates the writable buffer.
    unsafe {
        cbm_ui_config_path(path.as_mut_ptr(), path.len() as i32);
        PathBuf::from(CStr::from_ptr(path.as_ptr()).to_str().unwrap())
    }
}
fn check(enabled: bool, port: i32) {
    let cfg = load();
    assert_eq!((cfg.enabled, cfg.port), (enabled, port));
}
#[test]
fn config_load_defaults() {
    isolated_store_test(|| check(false, 9749))
}
#[test]
fn config_save_and_reload() {
    isolated_store_test(|| {
        save(true, 8080);
        check(true, 8080)
    })
}
#[test]
fn config_save_atomically_replaces_a_complete_generation() {
    isolated_store_test(|| {
        save(false, 11111);
        let mut old = File::open(path()).unwrap();
        save(true, 22222);
        let mut bytes = String::new();
        old.read_to_string(&mut bytes).unwrap();
        drop(old);
        assert!(bytes.contains("11111"));
        assert!(!bytes.contains("22222"));
        check(true, 22222);
    })
}
#[test]
fn config_overwrite() {
    isolated_store_test(|| {
        save(true, 9749);
        save(false, 9749);
        assert!(!load().enabled)
    })
}
#[test]
fn config_corrupt_file() {
    isolated_store_test(|| {
        fs::write(path(), "this is not json!!!").unwrap();
        check(false, 9749)
    })
}
#[test]
fn config_missing_fields() {
    isolated_store_test(|| {
        fs::write(path(), r#"{"ui_port": 5555}"#).unwrap();
        check(false, 5555)
    })
}
#[test]
fn config_daemon_start_honours_saved_ui_choice() {
    let disabled = UiConfig {
        enabled: false,
        port: 9749,
    };
    let enabled = UiConfig {
        enabled: true,
        port: 9749,
    };
    for (saved, requested, open, want) in [
        (&disabled as *const UiConfig, 0, false, 0),
        (&enabled, 0, false, 9749),
        (&disabled, 9800, false, 9800),
        (&disabled, 0, true, 9749),
        (&enabled, 9800, false, 9800),
        (&disabled, 9800, true, 9800),
        (ptr::null(), 9800, true, 0),
    ] {
        let mut port = -1;
        // SAFETY: Both saved configurations live through the loop. Null means no config.
        let start = unsafe {
            cbm_ui_config_daemon_start_ui(saved, requested, open, &mut port)
        };
        assert_eq!((start, port), (want != 0, want));
    }
}
