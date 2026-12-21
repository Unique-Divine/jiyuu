use super::*;

const UNSET: ClaudeContext<'static> = ClaudeContext {
    config_dir: None,
    previous_binary: None,
};

fn custom(config_dir: &str) -> ClaudeContext<'_> {
    ClaudeContext {
        config_dir: Some(config_dir.as_ref()),
        previous_binary: None,
    }
}

// C: cli_windows_claude_hook_command_is_shell_portable
#[test]
fn windows_claude_hook_command_is_shell_portable() {
    assert_eq!(
        build_claude_hook_command("cbm-session-reminder.cmd", None, true)
            .as_deref(),
        Ok("cmd.exe /d /v:off /s /c \
            '\"\"%USERPROFILE%\\.claude\\hooks\\cbm-session-reminder.cmd\"\"'")
    );
    let command = build_claude_hook_command(
        "cbm-subagent-reminder.cmd",
        Some("C:\\Users\\A & B\\.claude!100%"),
        true,
    )
    .unwrap();
    assert_eq!(
        command,
        "cmd.exe /d /v:off /s /c \
         '\"\"%CLAUDE_CONFIG_DIR%\\hooks\\cbm-subagent-reminder.cmd\"\"'"
    );
    assert!(!command.contains("A & B"));
    assert_eq!(
        build_claude_hook_command("../foreign.cmd", None, true),
        Err(HookError)
    );
}

#[test]
fn posix_claude_hook_command_quotes_a_custom_config_dir() {
    // On Windows this resolves to the cmd.exe form.
    if cfg!(unix) {
        assert_eq!(
            resolve_hook_command(&UNSET, "cbm-code-discovery-gate").as_deref(),
            Ok("\"$HOME/.claude/hooks/cbm-code-discovery-gate\"")
        );
    }
    let context = custom("/home/u/it's $(x)");
    assert_eq!(
        build_claude_hook_command(
            "cbm-session-reminder",
            context.config_dir.and_then(std::ffi::OsStr::to_str),
            false
        )
        .as_deref(),
        Ok("'/home/u/it'\\''s $(x)/hooks/cbm-session-reminder'")
    );
    // An empty value is the same as unset.
    assert_eq!(
        build_claude_hook_command("gate", Some(""), false).as_deref(),
        Ok("\"$HOME/.claude/hooks/gate\"")
    );
    for unsafe_name in ["", "a/b", "a b", "a'b", "$x"] {
        assert_eq!(
            build_claude_hook_command(unsafe_name, None, false),
            Err(HookError)
        );
    }
    let long = "d".repeat(BUF_1K);
    assert_eq!(
        build_claude_hook_command("gate", Some(&long), false),
        Err(HookError)
    );
}

#[test]
fn previous_and_released_commands_are_the_older_spellings() {
    assert_eq!(
        resolve_previous_hook_command(&UNSET, "cbm-session-reminder").as_deref(),
        Ok("\"$HOME/.claude/hooks/cbm-session-reminder\"")
    );
    assert_eq!(
        resolve_previous_hook_command(&custom("/c d"), "cbm-session-reminder")
            .as_deref(),
        Ok("'/c d/hooks/cbm-session-reminder'")
    );
    assert_eq!(
        resolve_released_hook_command(&UNSET, "cbm-session-reminder").as_deref(),
        Ok("~/.claude/hooks/cbm-session-reminder")
    );
    assert_eq!(
        resolve_released_hook_command(&custom("/c d"), "cbm-session-reminder")
            .as_deref(),
        Ok("/c d/hooks/cbm-session-reminder")
    );
    assert_eq!(resolve_released_hook_command(&UNSET, ""), Err(HookError));
    assert_eq!(resolve_previous_hook_command(&UNSET, "a/b"), Err(HookError));
}

#[test]
fn augment_commands_quote_the_binary_and_check_the_dialect() {
    assert_eq!(
        build_augment_command("/opt/it's mori").as_deref(),
        Ok("'/opt/it'\\''s mori' hook-augment")
    );
    assert_eq!(
        build_augment_dialect_command("/opt/mori", "devin").as_deref(),
        Ok("'/opt/mori' hook-augment --dialect devin")
    );
    for dialect in [
        "hermes", "qoder", "kimi", "devin", "cline", "gemini", "qwen",
        "factory", "augment",
    ] {
        assert!(build_augment_dialect_command("/opt/mori", dialect).is_ok());
    }
    assert_eq!(
        build_augment_dialect_command("/opt/mori", "copilot"),
        Err(HookError)
    );
    assert_eq!(build_augment_command("/opt/a\nb"), Err(HookError));
    assert_eq!(
        build_augment_command_windows("C:\\it's\\mori.exe").as_deref(),
        Ok("& 'C:\\it''s\\mori.exe' hook-augment")
    );
    assert_eq!(build_augment_command(&"b".repeat(BUF_8K)), Err(HookError));
}

// C: cli_qwen_windows_hook_command_uses_powershell_schema (command half)
// and cli_windows_optional_hooks_require_a_documented_shell (Qoder half).
#[test]
fn qwen_and_qoder_windows_commands_use_powershell() {
    let binary = "C:\\Program Files\\codebase-memory-mcp.exe";
    let qwen = build_qwen_hook_command(binary, true).unwrap();
    assert_eq!(qwen.shell, "powershell");
    assert_eq!(qwen.shell(), Some("powershell"));
    assert_eq!(
        qwen.command,
        "& 'C:\\Program Files\\codebase-memory-mcp.exe' hook-augment --dialect qwen"
    );
    let qoder = build_qoder_hook_command(binary, true).unwrap();
    assert_eq!(qoder.shell, "powershell");
    assert!(qoder.command.contains("& '"));
    assert!(qoder.command.contains("hook-augment --dialect qoder"));

    let posix = build_qoder_hook_command("/opt/mori", false).unwrap();
    assert_eq!(posix.shell(), None);
    assert_eq!(posix.command, "'/opt/mori' hook-augment --dialect qoder");
}

#[test]
fn claude_config_dir_prefers_the_environment_value() {
    assert_eq!(claude_config_dir(&UNSET, "/home/u"), "/home/u/.claude");
    assert_eq!(claude_config_dir(&custom("/cfg"), "/home/u"), "/cfg");
    assert_eq!(claude_config_dir(&custom(""), "/home/u"), "/home/u/.claude");
    assert_eq!(claude_config_dir(&UNSET, ""), "");
    // Cut like snprintf into a 1 KiB buffer, on a character boundary.
    let long = "é".repeat(600);
    let cut = claude_config_dir(&custom(&long), "/home/u");
    assert_eq!(cut.len(), 1022);
    assert!(long.starts_with(&cut));
}
