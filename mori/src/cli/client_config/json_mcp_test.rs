use serde_json::{Value, json};

use super::super::test_support::{Scratch, read};
use super::super::toml_mcp::{remove_codex_mcp_owned, upsert_codex_mcp};
use super::*;

const BINARY: &str = "/usr/local/bin/codebase-memory-mcp";
const NAME_KEY: &str = "\"codebase-memory-mcp\"";

fn parse(path: &str) -> Value {
    serde_json::from_str(&read(path)).unwrap()
}

// An `mcpServers` file whose entry of ours has only a command.
/// `path` as it reads inside a JSON string, where Windows separators are
/// escaped.
fn in_json(path: &str) -> String {
    path.replace('\\', "\\\\")
}

fn command_only(command: &str) -> String {
    format!(
        "{{\"mcpServers\":{{\"codebase-memory-mcp\":{{\"command\":\"{command}\"}}}}}}"
    )
}

// cli_editor_mcp_install
#[test]
fn editor_mcp_install() {
    let scratch = Scratch::new();
    let config = scratch.path(".cursor/mcp.json");

    assert_eq!(install_editor_mcp(BINARY, &config), AgentEdit::Ok);

    let data = read(&config);
    assert!(data.contains("mcpServers"));
    assert!(data.contains(NAME_KEY));
    assert!(data.contains(BINARY));
}

// cli_editor_mcp_idempotent
#[test]
fn editor_mcp_idempotent() {
    let scratch = Scratch::new();
    let config = scratch.path(".cursor/mcp.json");

    install_editor_mcp(BINARY, &config);
    assert_eq!(install_editor_mcp(BINARY, &config), AgentEdit::Ok);

    assert_eq!(read(&config).matches(NAME_KEY).count(), 1);
}

// cli_editor_mcp_repairs_known_previous_managed_entry
#[test]
fn editor_mcp_repairs_known_previous_managed_entry() {
    let scratch = Scratch::new();
    let stale_command = scratch.path("retired-install/codebase-memory-mcp");
    let original = command_only(&in_json(&stale_command));
    let config = scratch.write(".claude.json", &original);

    let result = with_previous_managed_mcp_command(Some(&stale_command), || {
        install_editor_mcp(BINARY, &config)
    });
    assert_eq!(result, AgentEdit::Ok);

    let data = read(&config);
    assert!(data.contains(BINARY));
    assert!(!data.contains(&in_json(&stale_command)));

    scratch.write(".claude.json", &original);
    assert_eq!(remove_editor_mcp_owned(BINARY, &config), AgentEdit::Ok);
    assert_eq!(read(&config), original);
}

// cli_editor_mcp_preserves_unrecorded_posix_absolute_entries_without_probe
#[cfg(unix)]
#[test]
fn editor_mcp_preserves_unrecorded_posix_absolute_entries_without_probe() {
    let scratch = Scratch::new();
    let config = scratch.path(".claude.json");
    let missing_command = scratch.path("missing/codebase-memory-mcp");
    let symlink_path = scratch.path("remote-link");
    let symlink_command = format!("{symlink_path}/codebase-memory-mcp");
    std::os::unix::fs::symlink("/net/cbm-audit-remote", &symlink_path).unwrap();

    for command in [
        missing_command.as_str(),
        "/net/attacker/share/codebase-memory-mcp",
        "/Volumes/remote/codebase-memory-mcp",
        symlink_command.as_str(),
    ] {
        let original = command_only(command);
        scratch.write(".claude.json", &original);
        assert_ne!(install_editor_mcp(BINARY, &config), AgentEdit::Ok);
        assert_eq!(read(&config), original);
    }

    std::fs::remove_file(&symlink_path).unwrap();
}

// cli_editor_mcp_preserves_unresolved_relative_entry
#[test]
fn editor_mcp_preserves_unresolved_relative_entry() {
    let scratch = Scratch::new();
    let config = scratch.path(".claude.json");
    for command in [
        "./custom-tool",
        "subdir/custom-tool",
        "${HOME}/custom-tool",
        "/opt/${CBM_HOME}/custom-tool",
        "C:/%CBM_HOME%/custom-tool",
    ] {
        let original = command_only(command);
        scratch.write(".claude.json", &original);

        assert_ne!(install_editor_mcp(BINARY, &config), AgentEdit::Ok);
        assert_eq!(read(&config), original);
    }

    let overlong_command = format!("/{}", "x".repeat(4998));
    let overlong_json = command_only(&overlong_command);
    scratch.write(".claude.json", &overlong_json);
    assert_ne!(install_editor_mcp(BINARY, &config), AgentEdit::Ok);
    assert_eq!(read(&config), overlong_json);
}

// cli_editor_mcp_rejects_unsafe_windows_probe_namespaces
#[test]
fn editor_mcp_rejects_unsafe_windows_probe_namespaces() {
    assert!(!mcp_command_path_probe_safe(
        "/mnt/remote/codebase-memory-mcp",
        false
    ));
    assert!(!mcp_command_path_probe_safe(
        "/tmp/codebase-memory-mcp",
        false
    ));
    assert!(mcp_command_path_probe_safe(
        "C:/local/codebase-memory-mcp",
        true
    ));
    assert!(mcp_command_path_probe_safe(
        "D:\\local\\codebase-memory-mcp",
        true
    ));
    assert!(!mcp_command_path_probe_safe(
        "//server/share/codebase-memory-mcp",
        true
    ));
    assert!(!mcp_command_path_probe_safe(
        "\\\\server\\share\\codebase-memory-mcp",
        true
    ));
    assert!(!mcp_command_path_probe_safe(
        "//?/C:/codebase-memory-mcp",
        true
    ));
    assert!(!mcp_command_path_probe_safe(
        "\\\\.\\pipe\\codebase-memory-mcp",
        true
    ));
}

// The C tests build paths with forward slashes, which need no JSON escape.
#[cfg(windows)]
fn forward_slashes(path: &str) -> String {
    path.replace('\\', "/")
}

// cli_editor_mcp_preserves_unsafe_windows_drive_probe
#[cfg(windows)]
#[test]
fn editor_mcp_preserves_unsafe_windows_drive_probe() {
    use std::path::Path;
    use std::process::Command;

    const INSTALLED: &str = "C:/installed/codebase-memory-mcp.exe";
    let scratch = Scratch::new();
    let config = scratch.path(".claude.json");

    let unused_drive = ('D'..='Z')
        .rev()
        .find(|drive| !Path::new(&format!("{drive}:\\")).exists())
        .unwrap();
    let missing_drive_json = command_only(&format!(
        "{unused_drive}:/cbm-missing/codebase-memory-mcp"
    ));
    scratch.write(".claude.json", &missing_drive_json);
    assert_ne!(install_editor_mcp(INSTALLED, &config), AgentEdit::Ok);
    assert_eq!(read(&config), missing_drive_json);

    let outside = Scratch::new();
    let junction = scratch.path("escape");
    let linked = Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(junction.replace('/', "\\"))
        .arg(outside.mkdir("target").replace('/', "\\"))
        .status()
        .unwrap();
    assert!(linked.success());

    let junction_json = command_only(&format!(
        "{}/codebase-memory-mcp",
        forward_slashes(&junction)
    ));
    scratch.write(".claude.json", &junction_json);
    assert_ne!(install_editor_mcp(INSTALLED, &config), AgentEdit::Ok);
    assert_eq!(read(&config), junction_json);

    std::fs::remove_dir(&junction).unwrap();
}

// cli_editor_mcp_preserves_windows_extensionless_commands
#[cfg(windows)]
#[test]
fn editor_mcp_preserves_windows_extensionless_commands() {
    const INSTALLED: &str = "C:/installed/codebase-memory-mcp.exe";
    let scratch = Scratch::new();
    let config = scratch.path(".claude.json");
    let original = command_only(&forward_slashes(&scratch.path("custom-tool")));

    for suffix in [".com", ".exe", ".bat", ".cmd", ".ps1", ".vbs", ".cbmshim"] {
        let executable = scratch.write(&format!("custom-tool{suffix}"), "live");
        scratch.write(".claude.json", &original);
        assert_ne!(install_editor_mcp(INSTALLED, &config), AgentEdit::Ok);
        assert_eq!(read(&config), original);
        std::fs::remove_file(&executable).unwrap();
    }

    scratch.write(".claude.json", &original);
    assert_ne!(install_editor_mcp(INSTALLED, &config), AgentEdit::Ok);
    assert_eq!(read(&config), original);
}

// cli_editor_mcp_refuses_foreign_shaped_entry
#[test]
fn editor_mcp_refuses_foreign_shaped_entry() {
    let scratch = Scratch::new();
    let config = scratch.write(
        ".claude.json",
        "{\"mcpServers\":{\"codebase-memory-mcp\":\
         {\"command\":\"/custom\",\"env\":{\"FOO\":\"1\"}}}}",
    );

    assert_ne!(install_editor_mcp(BINARY, &config), AgentEdit::Ok);

    let data = read(&config);
    assert!(data.contains("\"/custom\""));
    assert!(data.contains("FOO"));
}

// cli_editor_mcp_preserves_others
#[test]
fn editor_mcp_preserves_others() {
    let scratch = Scratch::new();
    let config = scratch.write(
        ".cursor/mcp.json",
        "{\"mcpServers\": {\"other-server\": {\"command\": \"/usr/bin/other\"}}}",
    );

    install_editor_mcp(BINARY, &config);

    let data = read(&config);
    assert!(data.contains("other-server"));
    assert!(data.contains("codebase-memory-mcp"));
}

// cli_editor_mcp_uninstall
#[test]
fn editor_mcp_uninstall() {
    let scratch = Scratch::new();
    let config = scratch.path(".cursor/mcp.json");

    install_editor_mcp(BINARY, &config);
    assert_eq!(remove_editor_mcp_owned(BINARY, &config), AgentEdit::Ok);

    assert!(!read(&config).contains(NAME_KEY));
}

// cli_junie_mcp_install_issue651
#[test]
fn junie_mcp_install_issue651() {
    let scratch = Scratch::new();
    let config = scratch.path(".junie/mcp/mcp.json");

    assert_eq!(upsert_junie_mcp(BINARY, &config), AgentEdit::Ok);

    let data = read(&config);
    assert!(data.contains("mcpServers"));
    assert!(data.contains(NAME_KEY));
    assert!(data.contains("\"codebase-memory-analysis\""));
    assert!(data.contains("\"codebase-memory-scout\""));
    assert!(data.contains(BINARY));
    assert!(data.contains("--tool-profile=analysis"));
    assert!(data.contains("--tool-profile=scout"));

    assert_eq!(upsert_junie_mcp(BINARY, &config), AgentEdit::Ok);

    let data = read(&config);
    assert_eq!(data.matches(NAME_KEY).count(), 1);
    assert_eq!(data.matches("\"codebase-memory-scout\"").count(), 1);
    assert_eq!(data.matches("\"codebase-memory-analysis\"").count(), 1);

    assert_eq!(remove_junie_mcp_owned(BINARY, &config), AgentEdit::Ok);

    let data = read(&config);
    assert!(!data.contains(NAME_KEY));
    assert!(!data.contains("\"codebase-memory-analysis\""));
    assert!(!data.contains("\"codebase-memory-scout\""));

    let partly_foreign = "{\"mcpServers\":{\
        \"codebase-memory-mcp\":{\"command\":\"/usr/local/bin/codebase-memory-mcp\",\
        \"args\":[]},\
        \"codebase-memory-scout\":{\"command\":\"/usr/local/bin/codebase-memory-mcp\",\
        \"args\":[\"--tool-profile=scout\"]},\
        \"codebase-memory-analysis\":{\"command\":\"/opt/user-tool\",\
        \"args\":[\"--private\"]}}}\n";
    scratch.write(".junie/mcp/mcp.json", partly_foreign);
    assert_eq!(remove_junie_mcp_owned(BINARY, &config), AgentEdit::Ok);
    let data = read(&config);
    assert!(!data.contains(NAME_KEY));
    assert!(!data.contains("\"codebase-memory-scout\""));
    assert!(data.contains("\"codebase-memory-analysis\""));
    assert!(data.contains("/opt/user-tool"));
}

// cli_junie_mcp_repairs_all_known_previous_aliases_atomically
#[test]
fn junie_mcp_repairs_all_known_previous_aliases_atomically() {
    let scratch = Scratch::new();
    let previous = scratch.path("retired-install/codebase-memory-mcp");
    let escaped = in_json(&previous);
    let original = format!(
        "{{\"mcpServers\":{{\
         \"codebase-memory-mcp\":{{\"command\":\"{escaped}\"}},\
         \"codebase-memory-scout\":{{\"command\":\"{escaped}\",\
         \"args\":[\"--tool-profile=scout\"]}},\
         \"codebase-memory-analysis\":{{\"command\":\"{escaped}\",\
         \"args\":[\"--tool-profile=analysis\"]}}}}}}"
    );
    let config = scratch.write("mcp.json", &original);

    let result = with_previous_managed_mcp_command(Some(&previous), || {
        upsert_junie_mcp(BINARY, &config)
    });

    let data = read(&config);
    assert_eq!(result, AgentEdit::Ok);
    assert!(!data.contains(&escaped));
    assert!(data.contains(NAME_KEY));
    assert!(data.contains("\"codebase-memory-scout\""));
    assert!(data.contains("\"codebase-memory-analysis\""));
    assert!(data.contains("--tool-profile=scout"));
    assert!(data.contains("--tool-profile=analysis"));
}

// cli_editor_mcp_field_repairs_annotated_entry_via_previous_issue1630
#[test]
fn editor_mcp_field_repairs_annotated_entry_via_previous_issue1630() {
    let scratch = Scratch::new();
    let config = scratch.write(
        ".claude.json",
        "{\n\
         \x20 // user config\n\
         \x20 \"mcpServers\": {\n\
         \x20   \"codebase-memory-mcp\": {\n\
         \x20     \"command\": \"/old/place/codebase-memory-mcp\",\n\
         \x20     \"enabled\": true,\n\
         \x20     \"timeout\": 5\n\
         \x20   },\n\
         \x20 },\n\
         }\n",
    );

    let result = with_previous_managed_mcp_command(
        Some("/old/place/codebase-memory-mcp"),
        || install_editor_mcp("/opt/codebase-memory-mcp", &config),
    );
    assert_eq!(result, AgentEdit::Ok);

    let data = read(&config);
    assert!(data.contains("\"command\": \"/opt/codebase-memory-mcp\""));
    assert!(!data.contains("/old/place/"));
    assert!(data.contains("\"enabled\": true"));
    assert!(data.contains("\"timeout\": 5"));
    assert!(data.contains("// user config"));
}

// cli_opencode_moved_entry_without_authority_refuses_issue1630
#[test]
fn opencode_moved_entry_without_authority_refuses_issue1630() {
    let scratch = Scratch::new();
    #[cfg(windows)]
    {
        let config = scratch.write(
            "opencode.jsonc",
            "{\n\
             \x20 \"mcp\": {\n\
             \x20   \"codebase-memory-mcp\": {\n\
             \x20     \"command\": \
             [\"C:\\\\cbm-definitely-missing\\\\codebase-memory-mcp.exe\"],\n\
             \x20     \"type\": \"local\"\n\
             \x20   }\n\
             \x20 }\n\
             }\n",
        );
        assert_eq!(
            upsert_opencode_mcp("/opt/codebase-memory-mcp", &config),
            AgentEdit::Ok
        );
    }
    #[cfg(not(windows))]
    {
        let config = scratch.write(
            "opencode.jsonc",
            "{\n\
             \x20 \"mcp\": {\n\
             \x20   \"codebase-memory-mcp\": {\n\
             \x20     \"command\": [\"/old/place/codebase-memory-mcp\"],\n\
             \x20     \"type\": \"local\"\n\
             \x20   }\n\
             \x20 }\n\
             }\n",
        );
        assert_ne!(
            upsert_opencode_mcp("/opt/codebase-memory-mcp", &config),
            AgentEdit::Ok
        );
        assert!(read(&config).contains("/old/place/"));
    }
}

// cli_opencode_owns_backslash_command_issue1582
#[test]
fn opencode_owns_backslash_command_issue1582() {
    let scratch = Scratch::new();
    let initial = "{\n\
        \x20 \"mcp\": {\n\
        \x20   \"codebase-memory-mcp\": {\n\
        \x20     \"enabled\": true,\n\
        \x20     \"type\": \"local\",\n\
        \x20     \"command\": [\"C:\\\\Users\\\\Admin\\\\Programs\\\\\
        codebase-memory-mcp\\\\codebase-memory-mcp.exe\"]\n\
        \x20   }\n\
        \x20 }\n\
        }\n";
    let config = scratch.write("opencode.json", initial);

    assert_eq!(
        upsert_opencode_mcp(
            "C:/Users/Admin/Programs/codebase-memory-mcp/codebase-memory-mcp.exe",
            &config
        ),
        AgentEdit::Ok
    );
    assert_eq!(read(&config), initial);
}

// cli_gemini_mcp_install
#[test]
fn gemini_mcp_install() {
    let scratch = Scratch::new();
    let config = scratch.path(".gemini/settings.json");

    assert_eq!(install_editor_mcp(BINARY, &config), AgentEdit::Ok);

    let data = read(&config);
    assert!(data.contains("mcpServers"));
    assert!(data.contains("codebase-memory-mcp"));
}

// cli_openclaw_mcp_install_uses_nested_servers
#[test]
fn openclaw_mcp_install_uses_nested_servers() {
    let scratch = Scratch::new();
    let config = scratch.path(".openclaw/openclaw.json");

    assert_eq!(install_openclaw_mcp(BINARY, &config), AgentEdit::Ok);

    let root = parse(&config);
    let entry = &root["mcp"]["servers"]["codebase-memory-mcp"];
    assert!(entry.is_object());
    assert_eq!(entry["command"].as_str(), Some(BINARY));
    assert_eq!(entry["args"].as_array().map(Vec::len), Some(0));
    assert!(root.get("mcpServers").is_none());
}

// cli_openclaw_mcp_preserves_existing_config
#[test]
fn openclaw_mcp_preserves_existing_config() {
    let scratch = Scratch::new();
    let config = scratch.write(
        ".openclaw/openclaw.json",
        "{\"theme\":\"dark\",\"mcp\":{\"servers\":{\"other\":{\"command\":\"x\"}}}}",
    );

    assert_eq!(install_openclaw_mcp(BINARY, &config), AgentEdit::Ok);

    let data = read(&config);
    assert!(data.contains("theme"));
    assert!(data.contains("other"));
    assert!(data.contains("codebase-memory-mcp"));
    assert!(!data.contains("\"mcpServers\""));
}

// cli_openclaw_mcp_preserves_valid_json5
#[test]
fn openclaw_mcp_preserves_valid_json5() {
    let scratch = Scratch::new();
    let config = scratch.write(
        ".openclaw/openclaw.json",
        "{ theme: 'dark', mcp: { servers: { other: { command: 'x' } } } }\n",
    );

    assert_eq!(install_openclaw_mcp(BINARY, &config), AgentEdit::Ok);

    let data = read(&config);
    assert!(data.contains("theme") && data.contains("dark"));
    assert!(data.contains("other") && data.contains("command"));
    assert!(data.contains("codebase-memory-mcp"));
}

// cli_openclaw_mcp_uninstall_uses_nested_servers
#[test]
fn openclaw_mcp_uninstall_uses_nested_servers() {
    let scratch = Scratch::new();
    let config = scratch.path(".openclaw/openclaw.json");

    assert_eq!(install_openclaw_mcp(BINARY, &config), AgentEdit::Ok);
    assert_eq!(remove_openclaw_mcp_owned(BINARY, &config), AgentEdit::Ok);

    let data = read(&config);
    assert!(data.contains("\"mcp\""));
    assert!(data.contains("\"servers\""));
    assert!(!data.contains(NAME_KEY));
    assert!(!data.contains("\"mcpServers\""));
}

// cli_vscode_mcp_install
#[test]
fn vscode_mcp_install() {
    let scratch = Scratch::new();
    let config = scratch.path("Code/User/mcp.json");

    assert_eq!(install_vscode_mcp(BINARY, &config), AgentEdit::Ok);

    let data = read(&config);
    assert!(data.contains("\"servers\""));
    assert!(data.contains("\"type\""));
    assert!(data.contains("\"stdio\""));
    assert!(data.contains("codebase-memory-mcp"));
    assert!(data.contains(BINARY));
}

// cli_vscode_mcp_uninstall
#[test]
fn vscode_mcp_uninstall() {
    let scratch = Scratch::new();
    let config = scratch.path("Code/User/mcp.json");

    install_vscode_mcp(BINARY, &config);
    assert_eq!(remove_vscode_mcp_owned(BINARY, &config), AgentEdit::Ok);

    assert!(!read(&config).contains(NAME_KEY));
}

// cli_vscode_profile_mcp_uninstall
// The C test removes through the uninstall command, which is outside this
// module. Here each config is removed directly.
#[test]
fn vscode_profile_mcp_uninstall() {
    let scratch = Scratch::new();
    let code_user = if cfg!(target_os = "macos") {
        "Library/Application Support/Code/User"
    } else if cfg!(windows) {
        "AppData/Roaming/Code/User"
    } else {
        ".config/Code/User"
    };
    let base_config = scratch.path(&format!("{code_user}/mcp.json"));
    let profile_config =
        scratch.path(&format!("{code_user}/profiles/profile-one/mcp.json"));
    let installed_binary = scratch.path(if cfg!(windows) {
        ".local/bin/codebase-memory-mcp.exe"
    } else {
        ".local/bin/codebase-memory-mcp"
    });

    for config in [&base_config, &profile_config] {
        assert_eq!(install_vscode_mcp(&installed_binary, config), AgentEdit::Ok);
    }
    for config in [&base_config, &profile_config] {
        assert_eq!(
            remove_vscode_mcp_owned(&installed_binary, config),
            AgentEdit::Ok
        );
        assert!(!read(config).contains("codebase-memory-mcp"));
    }
}

// cli_zed_mcp_install
#[test]
fn zed_mcp_install() {
    let scratch = Scratch::new();
    let config = scratch.path(".config/zed/settings.json");

    assert_eq!(install_zed_mcp(BINARY, &config), AgentEdit::Ok);

    let data = read(&config);
    assert!(data.contains("\"context_servers\""));
    assert!(data.contains("\"command\""));
    assert!(data.contains("\"args\""));
    assert!(data.contains("codebase-memory-mcp"));
    assert!(data.contains(BINARY));
}

// cli_zed_mcp_preserves_settings
#[test]
fn zed_mcp_preserves_settings() {
    let scratch = Scratch::new();
    let config = scratch.write(
        ".config/zed/settings.json",
        "{\"theme\": \"One Dark\", \"vim_mode\": true}",
    );

    install_zed_mcp(BINARY, &config);

    let data = read(&config);
    assert!(data.contains("One Dark"));
    assert!(data.contains("vim_mode"));
    assert!(data.contains("context_servers"));
    assert!(data.contains("codebase-memory-mcp"));
}

// cli_zed_mcp_uninstall
#[test]
fn zed_mcp_uninstall() {
    let scratch = Scratch::new();
    let config = scratch.path(".config/zed/settings.json");

    install_zed_mcp(BINARY, &config);
    assert_eq!(remove_zed_mcp_owned(BINARY, &config), AgentEdit::Ok);

    assert!(!read(&config).contains(NAME_KEY));
}

// cli_zed_mcp_jsonc_comments
#[test]
fn zed_mcp_jsonc_comments() {
    let scratch = Scratch::new();
    let config = scratch.write(
        ".config/zed/settings.json",
        "// Zed settings\n\
         {\n\
         \x20 \"theme\": \"One Dark\",\n\
         \x20 /* multi-line\n\
         \x20    comment */\n\
         \x20 \"vim_mode\": true,\n\
         }\n",
    );

    assert_eq!(install_zed_mcp(BINARY, &config), AgentEdit::Ok);

    let data = read(&config);
    assert!(data.contains("One Dark"));
    assert!(data.contains("vim_mode"));
    assert!(data.contains("codebase-memory-mcp"));
    assert!(data.contains("context_servers"));
}

// cli_opencode_accepts_entry_annotated_with_enabled_issue1630
#[test]
fn opencode_accepts_entry_annotated_with_enabled_issue1630() {
    let scratch = Scratch::new();
    let original = "{\n\
        \x20 \"$schema\": \"https://opencode.ai/config.json\",\n\
        \x20 \"mcp\": {\n\
        \x20   \"codebase-memory-mcp\": {\n\
        \x20     \"enabled\": true,\n\
        \x20     \"type\": \"local\",\n\
        \x20     \"command\": [\n\
        \x20       \"/usr/local/bin/codebase-memory-mcp\"\n\
        \x20     ]\n\
        \x20   }\n\
        \x20 }\n\
        }\n";
    let config = scratch.write("opencode.json", original);

    assert_eq!(upsert_opencode_mcp(BINARY, &config), AgentEdit::Ok);

    let after = read(&config);
    assert!(after.contains("\"enabled\": true"));
    assert_eq!(after, original);
}

// cli_opencode_still_refuses_foreign_command_issue1630
#[test]
fn opencode_still_refuses_foreign_command_issue1630() {
    let scratch = Scratch::new();
    let original = "{\n\
        \x20 \"mcp\": {\n\
        \x20   \"codebase-memory-mcp\": {\n\
        \x20     \"enabled\": true,\n\
        \x20     \"type\": \"local\",\n\
        \x20     \"command\": [\n\
        \x20       \"/opt/somebody-elses/binary\"\n\
        \x20     ]\n\
        \x20   }\n\
        \x20 }\n\
        }\n";
    let config = scratch.write("opencode.json", original);

    assert_ne!(upsert_opencode_mcp(BINARY, &config), AgentEdit::Ok);
    assert_eq!(read(&config), original);
}

// cli_mcp_installers_preserve_foreign_same_name_entries
#[test]
fn mcp_installers_preserve_foreign_same_name_entries() {
    let scratch = Scratch::new();
    let custom_tool = scratch.write("custom-tool", "#!/bin/sh\nexit 0\n");
    let foreign_json = format!(
        "{{\"mcpServers\":{{\"codebase-memory-mcp\":{{\"command\":\
         \"{custom_tool}\",\"args\":[]}}}},\"theme\":\"dark\"}}\n"
    );
    let foreign_toml = "[mcp_servers.codebase-memory-mcp]\n\
        command = \"/opt/user-tool\"\n\
        args = [\"--private\"]\n\
        env = { KEEP = \"yes\" }\n";

    let json_path = scratch.write("settings.json", &foreign_json);
    assert_ne!(
        install_editor_mcp("/opt/codebase-memory-mcp", &json_path),
        AgentEdit::Ok
    );
    assert_eq!(read(&json_path), foreign_json);
    scratch.write("settings.json", &foreign_json);
    assert_eq!(
        remove_editor_mcp_owned("/opt/codebase-memory-mcp", &json_path),
        AgentEdit::Ok
    );
    assert_eq!(read(&json_path), foreign_json);

    let toml_path = scratch.write("config.toml", foreign_toml);
    assert_ne!(
        upsert_codex_mcp("/opt/codebase-memory-mcp", &toml_path),
        AgentEdit::Ok
    );
    assert_eq!(read(&toml_path), foreign_toml);
    scratch.write("config.toml", foreign_toml);
    assert_eq!(
        remove_codex_mcp_owned("/opt/codebase-memory-mcp", &toml_path),
        AgentEdit::Ok
    );
    assert_eq!(read(&toml_path), foreign_toml);
}

// cli_zed_mcp_uses_args_format
#[test]
fn zed_mcp_uses_args_format() {
    let scratch = Scratch::new();
    let config = scratch.path("settings.json");

    install_zed_mcp(BINARY, &config);

    let root = parse(&config);
    let entry = &root["context_servers"]["codebase-memory-mcp"];
    assert_eq!(entry["args"].as_array().map(Vec::len), Some(0));
    assert!(entry.get("source").is_none());
}

// cli_zed_mcp_preserves_jsonc_comments
#[test]
fn zed_mcp_preserves_jsonc_comments() {
    let scratch = Scratch::new();
    let config = scratch.write(
        "settings.json",
        "{\n  // preserve the user's Zed setting\n  \"theme\": \"Ayu Dark\",\n}\n",
    );

    assert_eq!(install_zed_mcp(BINARY, &config), AgentEdit::Ok);

    let data = read(&config);
    assert!(data.contains("preserve the user's Zed setting"));
    assert!(data.contains("Ayu Dark"));
    assert!(data.contains("codebase-memory-mcp"));
}

// cli_upsert_opencode_mcp_fresh
#[test]
fn upsert_opencode_mcp_fresh() {
    let scratch = Scratch::new();
    let config = scratch.path("opencode.json");

    assert_eq!(upsert_opencode_mcp(BINARY, &config), AgentEdit::Ok);

    let data = read(&config);
    assert!(data.contains("codebase-memory-mcp"));
    assert!(data.contains(BINARY));
    assert!(data.contains("\"command\":[") || data.contains("\"command\": ["));
    assert!(
        data.contains("\"type\":\"local\"")
            || data.contains("\"type\": \"local\"")
    );
}

// cli_upsert_opencode_mcp_preserves_jsonc_comments
#[test]
fn upsert_opencode_mcp_preserves_jsonc_comments() {
    let scratch = Scratch::new();
    let config = scratch.write(
        "opencode.jsonc",
        "{\n  // keep this user explanation\n  \"theme\": \"dark\",\n}\n",
    );

    assert_eq!(upsert_opencode_mcp(BINARY, &config), AgentEdit::Ok);

    let data = read(&config);
    assert!(data.contains("keep this user explanation"));
    assert!(data.contains("theme") && data.contains("dark"));
    assert!(data.contains("codebase-memory-mcp"));
}

// cli_upsert_opencode_mcp_existing
#[test]
fn upsert_opencode_mcp_existing() {
    let scratch = Scratch::new();
    let config = scratch.write(
        "opencode.json",
        "{\"mcp\":{\"other-server\":{\"command\":\"/usr/bin/other\"}}}",
    );

    assert_eq!(upsert_opencode_mcp(BINARY, &config), AgentEdit::Ok);

    let data = read(&config);
    assert!(data.contains("other-server"));
    assert!(data.contains("codebase-memory-mcp"));
}

// cli_upsert_antigravity_mcp_fresh
#[test]
fn upsert_antigravity_mcp_fresh() {
    let scratch = Scratch::new();
    let config = scratch.path("mcp_config.json");

    assert_eq!(upsert_antigravity_mcp(BINARY, &config), AgentEdit::Ok);

    assert!(read(&config).contains("codebase-memory-mcp"));
}

// cli_upsert_antigravity_mcp_replace
#[test]
fn upsert_antigravity_mcp_replace() {
    let scratch = Scratch::new();
    let config =
        scratch.write("mcp_config.json", &command_only("codebase-memory-mcp"));

    assert_eq!(
        upsert_antigravity_mcp("/new/path/codebase-memory-mcp", &config),
        AgentEdit::Ok
    );

    let data = read(&config);
    assert!(!data.contains("\"command\":\"codebase-memory-mcp\""));
    assert!(data.contains("/new/path/codebase-memory-mcp"));
}

// Install into a config that already has another server, check our entry's
// fields, then remove it with the owned removal. An owned removal that names
// another binary leaves the entry.
fn round_trip(
    upsert: fn(&str, &str) -> AgentEdit,
    remove_owned: fn(&str, &str) -> AgentEdit,
    servers_key: &str,
    expected: Value,
) {
    let scratch = Scratch::new();
    let other = json!({ "command": "/usr/bin/other" });
    let config = scratch.write(
        "config.json",
        &json!({ servers_key: { "other": other } }).to_string(),
    );

    assert_eq!(upsert(BINARY, &config), AgentEdit::Ok);
    let servers = &parse(&config)[servers_key];
    assert_eq!(servers[DEFAULT_MCP_SERVER_NAME], expected);
    assert_eq!(servers["other"], other);

    assert_eq!(remove_owned("/opt/another/tool", &config), AgentEdit::Ok);
    assert_eq!(
        parse(&config)[servers_key][DEFAULT_MCP_SERVER_NAME],
        expected
    );

    assert_eq!(remove_owned(BINARY, &config), AgentEdit::Ok);
    let servers = &parse(&config)[servers_key];
    assert!(servers.get(DEFAULT_MCP_SERVER_NAME).is_none());
    assert_eq!(servers["other"], other);
}

// no C unit test
#[test]
fn kilo_mcp_round_trip() {
    round_trip(
        upsert_kilo_mcp,
        remove_kilo_mcp_owned,
        "mcp",
        json!({ "command": [BINARY], "type": "local" }),
    );
}

// no C unit test
#[test]
fn cline_mcp_round_trip() {
    round_trip(
        upsert_cline_mcp,
        remove_cline_mcp_owned,
        "mcpServers",
        json!({ "command": BINARY, "args": [] }),
    );
}

// no C unit test
#[test]
fn copilot_mcp_round_trip() {
    round_trip(
        upsert_copilot_mcp,
        remove_copilot_mcp_owned,
        "mcpServers",
        json!({ "command": BINARY, "args": [], "type": "local" }),
    );
}

// no C unit test
#[test]
fn factory_mcp_round_trip() {
    round_trip(
        upsert_factory_mcp,
        remove_factory_mcp_owned,
        "mcpServers",
        json!({ "command": BINARY, "args": [], "type": "stdio" }),
    );
}

// no C unit test
#[test]
fn crush_mcp_round_trip() {
    round_trip(
        upsert_crush_mcp,
        remove_crush_mcp_owned,
        "mcp",
        json!({ "command": BINARY, "args": [], "type": "stdio" }),
    );
}

// no C unit test
#[test]
fn crush_context_path_round_trip() {
    let scratch = Scratch::new();
    let config = scratch.write(
        "crush.json",
        "{\"options\":{\"context_paths\":[\"keep.md\"]}}",
    );
    let ours = "/home/user/.config/crush/AGENTS.md";

    assert_eq!(upsert_crush_context_path(&config, ours), AgentEdit::Ok);
    assert_eq!(upsert_crush_context_path(&config, ours), AgentEdit::Ok);
    assert_eq!(
        parse(&config)["options"]["context_paths"],
        json!(["keep.md", ours])
    );

    assert_eq!(remove_crush_context_path(&config, ours), AgentEdit::Ok);
    assert_eq!(
        parse(&config)["options"]["context_paths"],
        json!(["keep.md"])
    );
}

// no C unit test
#[test]
fn openclaw_compaction_round_trip() {
    let scratch = Scratch::new();
    let config = scratch.write(
        "openclaw.json",
        "{\"agents\":{\"defaults\":{\"compaction\":\
         {\"postCompactionSections\":[\"User Notes\"]}}}}",
    );
    let sections = "/agents/defaults/compaction/postCompactionSections";

    assert_eq!(upsert_openclaw_compaction(&config), AgentEdit::Ok);
    assert_eq!(upsert_openclaw_compaction(&config), AgentEdit::Ok);
    assert_eq!(
        parse(&config).pointer(sections),
        Some(&json!(["User Notes", OPENCLAW_COMPACTION_SECTION]))
    );

    assert_eq!(remove_openclaw_compaction(&config), AgentEdit::Ok);
    assert_eq!(
        parse(&config).pointer(sections),
        Some(&json!(["User Notes"]))
    );
}

// no C unit test
#[test]
fn openhands_settings_mcp_round_trip() {
    let scratch = Scratch::new();
    let config = scratch.write("settings.json", "{\"theme\":\"dark\"}");

    assert_eq!(
        upsert_openhands_settings_mcp(BINARY, &config),
        AgentEdit::Ok
    );
    let root = parse(&config);
    assert_eq!(root["theme"], "dark");
    assert_eq!(
        root["mcp_config"][DEFAULT_MCP_SERVER_NAME],
        json!({ "transport": "stdio", "command": BINARY, "enabled": true })
    );

    let installed = read(&config);
    assert_eq!(
        upsert_openhands_settings_mcp(BINARY, &config),
        AgentEdit::Ok
    );
    assert_eq!(read(&config), installed);

    assert_eq!(remove_openhands_settings_mcp(&config), AgentEdit::Ok);
    let root = parse(&config);
    assert_eq!(root["theme"], "dark");
    assert!(root.pointer("/mcp_config/codebase-memory-mcp").is_none());
}

// no C unit test
#[test]
fn openhands_settings_mcp_keeps_entry_with_extra_key() {
    let scratch = Scratch::new();
    let original = "{\"mcp_config\":{\"codebase-memory-mcp\":\
        {\"transport\":\"stdio\",\"command\":\"/opt/codebase-memory-mcp\",\
        \"enabled\":true,\"timeout\":5}}}";
    let config = scratch.write("settings.json", original);

    assert_eq!(
        upsert_openhands_settings_mcp(BINARY, &config),
        AgentEdit::Ok
    );
    assert_eq!(read(&config), original);

    assert_eq!(remove_openhands_settings_mcp(&config), AgentEdit::Error);
    assert_eq!(read(&config), original);
}

// no C unit test
#[test]
fn openhands_settings_mcp_leaves_other_shape() {
    let scratch = Scratch::new();
    let original = "{\"mcp_config\":{\"codebase-memory-mcp\":\
        {\"command\":\"/opt/user-tool\",\"args\":[\"--private\"]}}}";
    let config = scratch.write("settings.json", original);

    assert_eq!(
        upsert_openhands_settings_mcp(BINARY, &config),
        AgentEdit::Error
    );
    assert_eq!(read(&config), original);

    assert_eq!(remove_openhands_settings_mcp(&config), AgentEdit::Ok);
    assert_eq!(read(&config), original);
}

#[cfg(unix)]
#[test]
fn json_client_edit_preserves_non_utf8_path_bytes() {
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    let scratch = Scratch::new();
    let path = Path::new(&scratch.path(""))
        .join(std::ffi::OsStr::from_bytes(b"config-\xff.json"));
    assert_eq!(upsert_opencode_mcp_path(BINARY, &path), AgentEdit::Ok);
    assert!(std::fs::read_to_string(&path).unwrap().contains(BINARY));
    assert_eq!(remove_opencode_mcp_owned_path(BINARY, &path), AgentEdit::Ok);
    assert!(!std::fs::read_to_string(&path).unwrap().contains(BINARY));
}

// The C editor refused a string that is not UTF-8.
#[cfg(unix)]
#[test]
fn crush_context_refuses_a_path_that_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let scratch = Scratch::new();
    let config = scratch.write("crush.json", "{}\n");
    let odd =
        std::path::Path::new(std::ffi::OsStr::from_bytes(b"/h/\xff/notes.md"));
    assert_eq!(upsert_crush_context_path(&config, odd), AgentEdit::Error);
    assert_eq!(remove_crush_context_path(&config, odd), AgentEdit::Error);
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "{}\n");
}
