use super::*;
use crate::install::plan::Plan;

fn scratch(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "mori-editor-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

/// A `Code/User` directory with two profiles and one stray file.
fn code_user(name: &str) -> (std::path::PathBuf, String) {
    let dir = scratch(name);
    let user = dir.join("Code/User");
    std::fs::create_dir_all(user.join("profiles/one")).unwrap();
    std::fs::create_dir_all(user.join("profiles/two")).unwrap();
    std::fs::write(user.join("profiles/notes.txt"), "x").unwrap();
    let user = user.to_str().unwrap().to_owned();
    (dir, user)
}

#[test]
fn profile_scan_lists_directories_only() {
    let (dir, user) = code_user("scan");
    let mut found = vscode_profile_configs(user.as_ref());
    found.sort();
    assert_eq!(
        found,
        [
            format!("{user}/profiles/one/mcp.json"),
            format!("{user}/profiles/two/mcp.json")
        ]
    );
    assert!(
        vscode_profile_configs(format!("{user}/absent").as_ref()).is_empty()
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn profile_scan_follows_a_symlink_to_a_directory() {
    let (dir, user) = code_user("link");
    std::os::unix::fs::symlink(
        format!("{user}/profiles/one"),
        format!("{user}/profiles/linked"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        format!("{user}/profiles/gone"),
        format!("{user}/profiles/dangling"),
    )
    .unwrap();
    let found = vscode_profile_configs(user.as_ref());
    assert_eq!(found.len(), 3);
    assert!(found.contains(&format!("{user}/profiles/linked/mcp.json").into()));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn vscode_profiles_are_planned_and_previewed() {
    let (dir, user) = code_user("profiles");
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.plan = Some(Plan::default());
    engine.install_vscode_profile_configs(user.as_ref(), "/bin/mori", false);
    let json = engine.plan.take().unwrap().json(&[]).unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    let mut planned: Vec<&str> = value["config_files_planned"]
        .as_array()
        .unwrap()
        .iter()
        .map(|path| path.as_str().unwrap())
        .collect();
    planned.sort();
    let one = format!("{user}/profiles/one/mcp.json");
    let two = format!("{user}/profiles/two/mcp.json");
    assert_eq!(planned, [one.as_str(), two.as_str()]);

    engine.install_vscode_profile_configs(user.as_ref(), "/bin/mori", true);
    engine.uninstall_vscode_profile_configs(user.as_ref(), "/bin/mori", true);
    assert_eq!(engine.install_errors + engine.uninstall_errors, 0);
    let mut lines: Vec<String> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    lines.sort();
    assert_eq!(
        lines,
        [
            format!("  mcp: {one}"),
            format!("  mcp: {two}"),
            "VS Code:".to_owned(),
            "VS Code:".to_owned()
        ]
    );
    assert!(err.is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

// C test cli_windsurf_plan_uses_official_global_paths, one level below the
// entry point: the entry links the C environment reader, which pure-Rust
// tests do not have.
#[test]
fn windsurf_plan_records_both_paths_and_dry_run_prints_them() {
    let config = "/h/.codeium/windsurf/mcp_config.json";
    let rules = "/h/.codeium/windsurf/memories/global_rules.md";
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.plan = Some(Plan::default());
    engine.install_windsurf_config(
        "/bin/mori",
        config.as_ref(),
        rules.as_ref(),
        false,
    );
    let json = engine.plan.take().unwrap().json(&[]).unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["config_files_planned"], serde_json::json!([config]));
    assert_eq!(
        value["instruction_files_planned"],
        serde_json::json!([rules])
    );

    engine.install_windsurf_config(
        "/bin/mori",
        config.as_ref(),
        rules.as_ref(),
        true,
    );
    assert_eq!(engine.install_errors, 0);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!("Windsurf:\n  mcp: {config}\n  instructions: {rules}\n")
    );
    assert!(err.is_empty());
}

#[test]
fn kilo_legacy_paths_sit_in_the_retired_extension_storage() {
    let (config, rules) = kilo_legacy_paths("/h".as_ref());
    // Text, so the checks compare bytes and not path components.
    let config = config.to_str().unwrap();
    assert!(config.starts_with("/h/"));
    assert!(config.ends_with(
        "/Code/User/globalStorage/kilocode.kilo-code/settings/mcp_settings.json"
    ));
    #[cfg(all(unix, not(target_os = "macos")))]
    assert!(config.starts_with("/h/.config/Code/"));
    assert_eq!(
        rules,
        Path::new("/h/.kilocode/rules/codebase-memory-mcp.md")
    );
}

// A profile directory whose name is not UTF-8 is served, and the default
// profile's file beside the profiles is not created in its place.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn a_profile_directory_whose_name_is_not_utf8_is_served() {
    use std::os::unix::ffi::OsStrExt;
    let (dir, user) = code_user("bytes");
    let odd = Path::new(&user)
        .join("profiles")
        .join(std::ffi::OsStr::from_bytes(b"p\xff"));
    std::fs::create_dir_all(&odd).unwrap();
    assert!(
        vscode_profile_configs(user.as_ref()).contains(&odd.join("mcp.json"))
    );

    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.install_vscode_profile_configs(user.as_ref(), "/bin/mori", false);
    assert_eq!(engine.install_errors, 0);
    let config = odd.join("mcp.json");
    assert!(
        std::fs::read_to_string(&config)
            .unwrap()
            .contains("/bin/mori")
    );
    engine.uninstall_vscode_profile_configs(user.as_ref(), "/bin/mori", false);
    assert_eq!(engine.uninstall_errors, 0);
    assert!(
        !std::fs::read_to_string(&config)
            .unwrap_or_default()
            .contains("/bin/mori")
    );
    assert!(!Path::new(&user).join("mcp.json").exists());
    assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
    std::fs::remove_dir_all(dir).unwrap();
}
