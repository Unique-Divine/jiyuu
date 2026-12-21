use super::*;

fn scratch(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "mori-engine-add-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn suffix_needs_the_whole_tail() {
    assert!(filename_has_suffix("default.json", ".json"));
    assert!(filename_has_suffix(".json", ".json"));
    assert!(!filename_has_suffix("json", ".json"));
    assert!(!filename_has_suffix("notes.json.bak", ".json"));
}

// The entry points cannot be tested here: they reach the client directory
// resolvers, whose environment reads link only against the C build.

#[test]
fn profile_refs_skip_a_missing_directory_and_a_dry_run() {
    let dir = scratch("refs");
    let profiles = dir.join("agent-profiles");
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.openhands_update_profile_refs(
        profiles.to_str().unwrap().as_ref(),
        true,
        false,
    );
    std::fs::create_dir_all(profiles.join("nested.json")).unwrap();
    std::fs::write(profiles.join("default.json"), "{}").unwrap();
    std::fs::write(profiles.join("notes.md"), "x").unwrap();
    engine.openhands_update_profile_refs(
        profiles.to_str().unwrap().as_ref(),
        true,
        true,
    );
    engine.openhands_update_profile_refs(
        profiles.to_str().unwrap().as_ref(),
        false,
        true,
    );
    assert_eq!((engine.install_errors, engine.uninstall_errors), (0, 0));
    assert!(out.is_empty() && err.is_empty());
    assert_eq!(
        std::fs::read_to_string(profiles.join("default.json")).unwrap(),
        "{}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

// C matched `.json` on the raw name, so a profile whose name is not UTF-8
// is edited like any other, and the files beside it are left alone.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn a_profile_whose_name_is_not_utf8_gets_and_loses_the_ref() {
    use std::os::unix::ffi::OsStrExt;
    let dir = scratch("bytes");
    let profiles = dir.join("agent-profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    let odd = profiles.join(std::ffi::OsStr::from_bytes(b"odd-\xff.json"));
    std::fs::write(&odd, "{}").unwrap();
    std::fs::write(profiles.join("notes.md"), "x").unwrap();
    assert!(filename_has_suffix(odd.file_name().unwrap(), ".json"));

    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.openhands_update_profile_refs(&profiles, true, false);
    assert_eq!(engine.install_errors, 0);
    assert!(
        std::fs::read_to_string(&odd)
            .unwrap()
            .contains(DEFAULT_MCP_SERVER_NAME)
    );
    engine.openhands_update_profile_refs(&profiles, false, false);
    assert_eq!(engine.uninstall_errors, 0);
    assert!(
        !std::fs::read_to_string(&odd)
            .unwrap()
            .contains(DEFAULT_MCP_SERVER_NAME)
    );
    assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
    assert_eq!(
        std::fs::read_to_string(profiles.join("notes.md")).unwrap(),
        "x"
    );
    std::fs::remove_dir_all(dir).unwrap();
}
