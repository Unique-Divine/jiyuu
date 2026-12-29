use super::*;

const BINARY: &str = "/usr/local/bin/codebase-memory-mcp";

// C: cli_hook_gate_script_no_predictable_tmp_issue384 and
// cli_hook_scripts_platform_shape_issue929 (script text)
#[test]
fn posix_claude_scripts_are_stateless_bash_wrappers() {
    assert_eq!(
        current_hook_script(ClaudeScript::Gate, BINARY, false).as_deref(),
        Ok("#!/usr/bin/env bash\n\
            # codebase-memory-mcp search augmenter (Claude Code PreToolUse).\n\
            # NOTE: the legacy filename is kept for zero-migration upgrades.\n\
            # Despite the name this NEVER blocks a tool call - it only adds\n\
            # graph context. Any failure is silent (exit 0, no output).\n\
            BIN='/usr/local/bin/codebase-memory-mcp'\n\
            [ -x \"$BIN\" ] || exit 0\n\
            \"$BIN\" hook-augment 2>/dev/null\n\
            exit 0\n")
    );
    assert_eq!(
        current_hook_script(ClaudeScript::Session, BINARY, false).as_deref(),
        Ok("#!/usr/bin/env bash\n\
            # SessionStart context adapter installed by codebase-memory-mcp.\n\
            # Fail-open: it never blocks or logs hook/prompt content.\n\
            BIN='/usr/local/bin/codebase-memory-mcp'\n\
            [ -x \"$BIN\" ] || exit 0\n\
            \"$BIN\" hook-augment 2>/dev/null\n\
            exit 0\n")
    );
    for script in ClaudeScript::ALL {
        let text = current_hook_script(script, BINARY, false).unwrap();
        assert!(text.starts_with("#!/usr/bin/env bash"));
        assert!(!text.contains("/tmp"));
        assert!(!text.contains("PPID"));
        assert!(text.contains("hook-augment"));
    }
    assert!(
        current_hook_script(ClaudeScript::Subagent, BINARY, false)
            .unwrap()
            .contains("# SubagentStart context adapter installed by")
    );
}

// C: cli_hook_scripts_platform_shape_issue929 (Windows text)
#[test]
fn windows_claude_scripts_are_cmd_files() {
    assert_eq!(
        current_hook_script(ClaudeScript::Gate, "C:\\50%^\\mori.exe", true)
            .as_deref(),
        Ok("@echo off\r\n\
            setlocal DisableDelayedExpansion\r\n\
            REM PreToolUse search and read coverage adapter installed by \
            codebase-memory-mcp.\r\n\
            REM Fail-open: it never blocks or logs hook or prompt content.\r\n\
            set \"BIN=C:\\50%%^^\\mori.exe\"\r\n\
            if not exist \"%BIN%\" exit /b 0\r\n\
            \"%BIN%\" hook-augment 2>NUL\r\n\
            exit /b 0\r\n")
    );
    for (script, description) in [
        (
            ClaudeScript::Session,
            "REM SessionStart context adapter installed",
        ),
        (
            ClaudeScript::Subagent,
            "REM SubagentStart context adapter installed",
        ),
    ] {
        let text = current_hook_script(script, BINARY, true).unwrap();
        assert!(text.starts_with("@echo off"));
        assert!(text.contains(description));
        assert!(!text.contains("#!/usr/bin/env bash"));
    }
    assert_eq!(
        current_hook_script(ClaudeScript::Gate, "C:\\a\"b", true),
        Err(HookError)
    );
}

// C: cli_claude_hook_scripts_shell_quote_binary_path (script half)
#[test]
fn claude_hook_scripts_shell_quote_binary_path() {
    let binary = "/opt/$(touch cbm-hook-pwned)/it's codebase-memory-mcp";
    for script in ClaudeScript::ALL {
        let text = current_hook_script(script, binary, false).unwrap();
        assert!(text.contains("BIN='"));
        assert!(text.contains("'\\''"));
        assert!(!text.contains("BIN=\""));
    }
    assert_eq!(
        current_hook_script(ClaudeScript::Gate, "/opt/a\nb", false),
        Err(HookError)
    );
    assert_eq!(
        current_hook_script(ClaudeScript::Gate, &"b".repeat(BUF_8K), false),
        Err(HookError)
    );
}

#[test]
fn script_names_follow_the_platform() {
    for script in ClaudeScript::ALL {
        let expected = if cfg!(windows) {
            format!("{}.cmd", script.legacy_name())
        } else {
            script.legacy_name().to_owned()
        };
        assert_eq!(script.name(), expected);
        assert_eq!(ClaudeScript::from_name(script.name()), Some(script));
    }
    assert_eq!(ClaudeScript::Gate.legacy_name(), "cbm-code-discovery-gate");
    assert_eq!(ClaudeScript::Session.legacy_name(), "cbm-session-reminder");
    assert_eq!(
        ClaudeScript::Subagent.legacy_name(),
        "cbm-subagent-reminder"
    );
    assert_eq!(ClaudeScript::from_name("other"), None);
}

// The texts the C tests keep as test_released_*_hook_script and
// test_build_released_gate_hook_script.
#[test]
fn released_scripts_are_the_shipped_bytes() {
    assert_eq!(
        build_released_gate_script("/opt/codebase-memory-mcp").as_deref(),
        Ok("#!/usr/bin/env bash\n\
            # codebase-memory-mcp search augmenter (Claude Code PreToolUse).\n\
            # NOTE: the legacy filename is kept for zero-migration upgrades.\n\
            # Despite the name this NEVER blocks a tool call - it only adds\n\
            # graph context. Any failure is silent (exit 0, no output).\n\
            BIN=\"/opt/codebase-memory-mcp\"\n\
            [ -x \"$BIN\" ] || exit 0\n\
            \"$BIN\" hook-augment 2>/dev/null\n\
            exit 0\n")
    );
    assert_eq!(build_released_gate_script("/opt/a\"b"), Err(HookError));
    assert_eq!(
        released_hook_scripts(ClaudeScript::Gate, "/opt/a\"b").len(),
        0
    );
    assert_eq!(
        released_hook_scripts(ClaudeScript::Gate, "/opt/mori").len(),
        1
    );
    assert_eq!(
        released_hook_scripts(ClaudeScript::Session, "/opt/mori"),
        [RELEASED_SESSION_SCRIPT]
    );
    assert_eq!(
        released_hook_scripts(ClaudeScript::Subagent, "/opt/mori"),
        [RELEASED_SUBAGENT_SCRIPT]
    );
    assert!(RELEASED_SESSION_SCRIPT.starts_with(
        "#!/usr/bin/env bash\n# SessionStart hook: remind agent to use \
         codebase-memory-mcp tools.\n"
    ));
    assert!(RELEASED_SESSION_SCRIPT.ends_with(
        "3. If a project is not indexed yet, run index_repository FIRST.\nREMINDER\n"
    ));
    assert_eq!(RELEASED_SESSION_SCRIPT.len(), 885);
    assert!(RELEASED_SUBAGENT_SCRIPT.contains(
        "{\"hookSpecificOutput\":{\"hookEventName\":\"SubagentStart\",\
         \"additionalContext\":\"Code discovery: prefer codebase-memory-mcp tools \
         (search_graph, trace_path, get_code_snippet, query_graph, get_architecture, \
         search_code) over grep/file-read for navigating code. Use Grep/Glob/Read for \
         text, configs, and non-code files.\"}}\nREMINDER\n"
    ));
    assert_eq!(RELEASED_SUBAGENT_SCRIPT.len(), 584);
}

// C: cli_augment_installs_session_context_and_subagent (script text)
#[test]
fn augment_adapter_scripts() {
    assert_eq!(
        augment_session_script("/opt/it's mori", false).as_deref(),
        Ok("#!/bin/sh\n\
            # SessionStart adapter installed by codebase-memory-mcp.\n\
            BIN='/opt/it'\\''s mori'\n\
            [ -x \"$BIN\" ] || exit 0\n\
            exec \"$BIN\" hook-augment --event SessionStart 2>/dev/null\n")
    );
    assert_eq!(
        augment_coverage_script("/opt/mori", false).as_deref(),
        Ok("#!/bin/sh\n\
            # PostToolUse view adapter installed by codebase-memory-mcp.\n\
            BIN='/opt/mori'\n\
            [ -x \"$BIN\" ] || exit 0\n\
            exec \"$BIN\" hook-augment --dialect augment 2>/dev/null\n")
    );
    assert_eq!(
        augment_session_script("C:\\it's\\mori.exe", true).as_deref(),
        Ok("# SessionStart adapter installed by codebase-memory-mcp.\n\
            $bin = 'C:\\it''s\\mori.exe'\n\
            if (-not (Test-Path -LiteralPath $bin -PathType Leaf)) { exit 0 }\n\
            & $bin hook-augment --event SessionStart 2>$null\n\
            exit 0\n")
    );
    assert!(
        augment_coverage_script("C:\\mori.exe", true)
            .unwrap()
            .contains("& $bin hook-augment --dialect augment 2>$null\n")
    );
    assert_eq!(augment_session_script("/opt/a\tb", false), Err(HookError));
}

// C: cli_hook_augment_cline_lifecycle_contract covers the runtime side; the
// installed script and path shapes are checked here.
#[test]
fn cline_adapter_scripts_and_paths() {
    assert_eq!(
        CLINE_CONTEXT_EVENTS,
        ["TaskStart", "TaskResume", "UserPromptSubmit", "PreCompact"]
    );
    assert_eq!(
        cline_context_script("/opt/mori", "TaskStart", false).as_deref(),
        Ok("#!/bin/sh\n\
            # Cline TaskStart context adapter installed by codebase-memory-mcp.\n\
            BIN='/opt/mori'\n\
            [ -x \"$BIN\" ] || exit 0\n\
            exec \"$BIN\" hook-augment --dialect cline --event TaskStart 2>/dev/null\n")
    );
    assert_eq!(
        cline_context_script("C:\\mori.exe", "PreCompact", true).as_deref(),
        Ok(
            "# Cline PreCompact context adapter installed by codebase-memory-mcp.\n\
            $bin = 'C:\\mori.exe'\n\
            if (-not (Test-Path -LiteralPath $bin -PathType Leaf)) { exit 0 }\n\
            & $bin hook-augment --dialect cline --event PreCompact 2>$null\n\
            exit 0\n"
        )
    );
    assert_eq!(
        cline_hook_path_for("/home/u/Documents/Cline", "TaskStart", false)
            .as_deref(),
        Ok(std::path::Path::new(
            "/home/u/Documents/Cline/hooks/TaskStart"
        ))
    );
    assert_eq!(
        cline_hook_path_for("C:/Cline", "TaskStart", true).as_deref(),
        Ok(std::path::Path::new("C:/Cline/hooks/TaskStart.ps1"))
    );
    assert_eq!(
        cline_hook_path_for(&"r".repeat(BUF_1K), "TaskStart", false),
        Err(HookError)
    );
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let root = std::ffi::OsStr::from_bytes(b"/h/\xff/Cline");
        assert_eq!(
            cline_hook_path_for(root, "TaskStart", false)
                .unwrap()
                .as_os_str()
                .as_bytes(),
            b"/h/\xff/Cline/hooks/TaskStart"
        );
    }
}
