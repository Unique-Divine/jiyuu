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
        profiles.to_str().unwrap(),
        true,
        false,
    );
    std::fs::create_dir_all(profiles.join("nested.json")).unwrap();
    std::fs::write(profiles.join("default.json"), "{}").unwrap();
    std::fs::write(profiles.join("notes.md"), "x").unwrap();
    engine.openhands_update_profile_refs(profiles.to_str().unwrap(), true, true);
    engine.openhands_update_profile_refs(
        profiles.to_str().unwrap(),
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
