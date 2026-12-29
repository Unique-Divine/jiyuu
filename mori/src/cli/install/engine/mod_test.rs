use super::*;

fn scratch(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "mori-engine-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn errors_count_per_direction_and_uninstall_lists_them() {
    let dir = scratch("errors");
    let file = dir.join("mcp.json");
    std::fs::write(&file, "12345").unwrap();
    let file = file.to_str().unwrap();
    let missing = dir.join("absent.json");
    let missing = missing.to_str().unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.record_error(false, "Cursor", "mcp_install", file);
    engine.record_error_with_reason(
        true,
        "Codex CLI",
        "hook_uninstall",
        missing,
        Some("config_read"),
    );
    assert_eq!((engine.install_errors, engine.uninstall_errors), (1, 1));
    engine.failures_report(true);
    engine.failures_reset();
    engine.failures_report(false);
    assert_eq!(
        String::from_utf8(err).unwrap(),
        format!(
            concat!(
                "error: agent_config agent=Cursor op=mcp_install path={file} ",
                "(target: regular file, 5 bytes)\n",
                "error: agent_config agent=Codex CLI op=hook_uninstall ",
                "path={missing} reason=config_read ",
                "(target: does not exist or cannot be inspected)\n",
                "\nerror: uninstall dry-run finished with 1 agent ",
                "configuration(s) left uncleaned:\n",
                "  Codex CLI (hook_uninstall): {missing} reason=config_read ",
                "(target: does not exist or cannot be inspected)\n",
                "Remove the codebase-memory-mcp entries from these files by hand.\n",
            ),
            file = file,
            missing = missing
        )
    );
    std::fs::remove_dir_all(dir).unwrap();
}

// APFS refuses to create a name that is not UTF-8.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn error_details_inspect_the_native_target_path() {
    use std::os::unix::ffi::OsStrExt;

    let dir = scratch("raw-error");
    let path = dir.join(std::ffi::OsStr::from_bytes(b"config-\xff.json"));
    std::fs::write(&path, b"12345").unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.record_error(true, "Cursor", "mcp_uninstall", &path);
    assert!(engine.failures[0].detail.contains("regular file, 5 bytes"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn plan_mode_records_targets_and_prints_nothing() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.plan = Some(Plan::default());
    engine.hooks = false;
    engine.plan_record("Codex CLI", "hook", "/h/.codex/config.toml");
    engine.install_agent_skill("Pi", "/h/.pi/agent/skills", false, false);
    engine.install_managed_agent_instructions("Pi", "/h/AGENTS.md", false);
    let json = engine.plan.take().unwrap().json(&[]).unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["hooks_planned"], serde_json::json!([]));
    assert_eq!(
        value["skill_files_planned"],
        serde_json::json!(["/h/.pi/agent/skills/codebase-memory/SKILL.md"])
    );
    assert_eq!(
        value["instruction_files_planned"],
        serde_json::json!([
            "/h/.pi/agent/skills/codebase-memory/SKILL.md",
            "/h/AGENTS.md"
        ])
    );
    assert!(out.is_empty() && err.is_empty());
}

#[test]
fn config_parent_needs_a_separator_and_a_path_that_fits() {
    assert!(!prepare_config_parent(""));
    assert!(!prepare_config_parent("config.toml"));
    assert!(prepare_config_parent("/config.toml"));
    assert!(!prepare_config_parent(&format!("/{}", "a".repeat(BUF_1K))));
}

#[test]
fn paths_compare_across_separator_styles() {
    assert!(json_mcp_paths_equal("C:\\bin\\mori", "C:/bin/mori"));
    assert!(!json_mcp_paths_equal("/bin/mori", "/bin/mori2"));
    assert_eq!(
        json_mcp_paths_equal("/Bin/mori", "/bin/mori"),
        cfg!(windows)
    );
}
