use std::path::Path;

use super::super::test_support::{Scratch, read};
use super::*;

const WINDOWS_BINARY: &str = "C:\\Program Files\\codebase-memory-mcp.exe";

// cli_copilot_manifest_adds_posttooluse_search_hook
#[test]
fn copilot_manifest_adds_posttooluse_search_hook() {
    let binary = "/usr/local/bin/codebase-memory-mcp";
    let current = build_copilot_hook_manifest(binary, true).unwrap();
    let previous = build_copilot_hook_manifest(binary, false).unwrap();
    let doc: serde_json::Value = serde_json::from_str(&current).unwrap();
    let hooks = &doc["hooks"];
    let post = hooks["PostToolUse"].as_array().unwrap();
    let entry = &post[0];
    let bash = entry["bash"].as_str().unwrap();
    let powershell = entry["powershell"].as_str().unwrap();
    let command = "hook-augment --event PostToolUse --dialect copilot";
    assert!(hooks.get("sessionStart").is_some());
    assert!(hooks.get("subagentStart").is_some());
    assert_eq!(post.len(), 1);
    assert_eq!(
        entry["matcher"].as_str(),
        Some("Bash|Grep|Glob|bash|powershell|grep|rg|glob")
    );
    assert!(bash.contains(command));
    assert!(powershell.starts_with("& "));
    assert!(powershell.contains(command));
    assert_eq!(entry["timeoutSec"].as_i64(), Some(5));

    assert!(previous.contains("sessionStart"));
    assert!(previous.contains("subagentStart"));
    assert!(!previous.contains("PostToolUse"));
}

// cli_copilot_install_upgrades_previous_manifest
#[test]
fn copilot_install_upgrades_previous_manifest() {
    let scratch = Scratch::new();
    let binary = scratch.path(".local/bin/codebase-memory-mcp");
    let previous = build_copilot_hook_manifest(&binary, false).unwrap();
    let current = build_copilot_hook_manifest(&binary, true).unwrap();
    let manifest =
        scratch.write(".copilot/hooks/codebase-memory-mcp.json", &previous);

    assert_eq!(upsert_copilot_hooks(&binary, &manifest), AgentEdit::Ok);
    assert_eq!(read(&manifest), current);
    assert_eq!(upsert_copilot_hooks(&binary, &manifest), AgentEdit::Ok);
    assert_eq!(read(&manifest), current);
    assert_eq!(remove_copilot_hooks(&manifest, &binary), AgentEdit::Ok);
    assert!(!Path::new(&manifest).exists());

    scratch.write(".copilot/hooks/codebase-memory-mcp.json", &previous);
    assert_eq!(remove_copilot_hooks(&manifest, &binary), AgentEdit::Ok);
    assert!(!Path::new(&manifest).exists());

    let foreign = "{\"version\": 1, \"hooks\": {}}\n";
    scratch.write(".copilot/hooks/codebase-memory-mcp.json", foreign);
    assert_eq!(upsert_copilot_hooks(&binary, &manifest), AgentEdit::Error);
    assert_eq!(read(&manifest), foreign);
    assert_eq!(remove_copilot_hooks(&manifest, &binary), AgentEdit::Ok);
    assert_eq!(read(&manifest), foreign);
}

// cli_qoder_migrates_user_prompt_hook_to_lifecycle_and_read
#[cfg(unix)]
#[test]
fn qoder_migrates_user_prompt_hook_to_lifecycle_and_read() {
    assert!(
        build_qoder_hook_command("/opt/codebase-memory-mcp", false).is_some()
    );
}

// cli_qwen_windows_hook_command_uses_powershell_schema
#[test]
fn qwen_windows_hook_command_uses_powershell_schema() {
    let hook = build_qwen_hook_command(WINDOWS_BINARY, true).unwrap();
    assert_eq!(hook.shell, "powershell");
    assert!(hook.command.contains("& '"));
    assert!(hook.command.contains("hook-augment"));
    assert!(hook.command.contains("--dialect qwen"));
}

// cli_windows_optional_hooks_require_a_documented_shell
#[test]
fn windows_optional_hooks_require_a_documented_shell() {
    for withheld in ["gitlab", "devin", "factory"] {
        assert!(!optional_hook_supported(Some(withheld), true));
        assert!(optional_hook_supported(Some(withheld), false));
    }
    assert!(!optional_hook_supported(Some("cline"), true));
    assert!(!optional_hook_supported(Some("cline"), false));
    for supported in ["kimi", "hermes", "qoder"] {
        assert!(optional_hook_supported(Some(supported), true));
        assert!(optional_hook_supported(Some(supported), false));
    }

    let hook = build_qoder_hook_command(WINDOWS_BINARY, true).unwrap();
    assert_eq!(hook.shell, "powershell");
    assert!(hook.command.contains("& '"));
    assert!(hook.command.contains("hook-augment --dialect qoder"));
}

// no C unit test
#[test]
fn optional_hook_needs_an_agent_name() {
    assert!(!optional_hook_supported(None, true));
    assert!(!optional_hook_supported(None, false));
}

// no C unit test
#[test]
fn augment_commands_quote_the_binary() {
    let binary = "/opt/mori bin/codebase-memory-mcp";
    assert_eq!(
        build_augment_command(binary).as_deref(),
        Some("'/opt/mori bin/codebase-memory-mcp' hook-augment")
    );
    assert_eq!(
        build_augment_command_windows(WINDOWS_BINARY).as_deref(),
        Some("& 'C:\\Program Files\\codebase-memory-mcp.exe' hook-augment")
    );
    assert_eq!(
        build_augment_dialect_command(binary, "kimi").as_deref(),
        Some("'/opt/mori bin/codebase-memory-mcp' hook-augment --dialect kimi")
    );
    assert_eq!(build_augment_dialect_command(binary, "copilot"), None);
    assert_eq!(
        build_qoder_hook_command(binary, false),
        Some(DialectHookCommand {
            command: "'/opt/mori bin/codebase-memory-mcp' hook-augment \
                      --dialect qoder"
                .to_owned(),
            shell: "",
        })
    );
}

// no C unit test
#[test]
fn augment_commands_escape_an_apostrophe() {
    let binary = "/home/o'brien/codebase-memory-mcp";
    assert_eq!(
        build_augment_command(binary).as_deref(),
        Some("'/home/o'\\''brien/codebase-memory-mcp' hook-augment")
    );
    assert_eq!(
        build_augment_command_windows(binary).as_deref(),
        Some("& '/home/o''brien/codebase-memory-mcp' hook-augment")
    );
    assert_eq!(
        build_copilot_hook_command(binary, "SessionStart", true).as_deref(),
        Some(
            "& '/home/o''brien/codebase-memory-mcp' hook-augment \
             --event SessionStart --dialect copilot"
        )
    );
}

// no C unit test
#[test]
fn hook_commands_refuse_a_control_character() {
    let binary = "/opt/bad\npath/codebase-memory-mcp";
    assert_eq!(build_augment_command(binary), None);
    assert_eq!(build_augment_command_windows(binary), None);
    assert_eq!(build_augment_dialect_command(binary, "qwen"), None);
    assert_eq!(build_qwen_hook_command(binary, true), None);
    assert_eq!(
        build_copilot_hook_command(binary, "SessionStart", false),
        None
    );
    assert_eq!(build_copilot_hook_manifest(binary, true), None);
    assert_eq!(build_augment_command("/opt/\u{7f}"), None);
}

// no C unit test
#[test]
fn copilot_hook_command_refuses_an_unknown_event() {
    let binary = "/opt/codebase-memory-mcp";
    assert_eq!(
        build_copilot_hook_command(binary, "PreToolUse", false),
        None
    );
    assert_eq!(
        build_copilot_hook_command(binary, "SubagentStart", false).as_deref(),
        Some(
            "'/opt/codebase-memory-mcp' hook-augment --event SubagentStart \
             --dialect copilot"
        )
    );
}

// no C unit test. The expected files are the output of the C function,
// compiled with yyjson, for the same path.
#[test]
fn copilot_manifest_matches_the_c_output() {
    let binary = "/opt/it's here/codebase-memory-mcp";
    assert_eq!(
        build_copilot_hook_manifest(binary, true).as_deref(),
        Some(include_str!("testdata/copilot_hooks.json"))
    );
    assert_eq!(
        build_copilot_hook_manifest(binary, false).as_deref(),
        Some(include_str!("testdata/copilot_hooks_lifecycle_only.json"))
    );
}
