use super::super::test_support::{
    Scratch, count, count_hook_command, hooks_of, read,
};
use super::*;
use crate::hooks::HookError;
use crate::hooks::node::Node;

const BINARY: &str = "/opt/codebase-memory-mcp";

// C: cli_upsert_gemini_hook_fresh
#[test]
fn upsert_gemini_hook_fresh() {
    let scratch = Scratch::new("gemini-fresh");
    let path = scratch.path("settings.json");
    assert_eq!(upsert_gemini_hooks(&path), Ok(()));
    let data = read(&path);
    assert!(data.contains("BeforeTool"));
    assert!(data.contains("codebase-memory-mcp"));
    assert!(data.contains("google_web_search"));
    assert!(data.contains("hookSpecificOutput"));
    assert!(data.contains("additionalContext"));
    // The reminder hook has no timeout.
    assert!(!data.contains("timeout"));
}

// C: cli_upsert_gemini_hook_existing
#[test]
fn upsert_gemini_hook_existing() {
    let scratch = Scratch::new("gemini-existing");
    let path = scratch.write(
        "settings.json",
        "{\"hooks\":{\"BeforeTool\":[{\"matcher\":\"shell\",\
         \"hooks\":[{\"type\":\"command\",\"command\":\"echo guard\"}]}]}}",
    );
    assert_eq!(upsert_gemini_hooks(&path), Ok(()));
    let data = read(&path);
    assert!(data.contains("codebase-memory-mcp"));
    assert_eq!(hooks_of(&data, "BeforeTool", Some("shell")).len(), 1);
}

// C: cli_upsert_gemini_hook_replace
#[test]
fn upsert_gemini_hook_replace() {
    let scratch = Scratch::new("gemini-replace");
    let path = scratch.write(
        "settings.json",
        "{\"hooks\":{\"BeforeTool\":[{\"matcher\":\"google_search|read_file|grep_search\",\
         \"hooks\":[{\"type\":\"command\",\
         \"command\":\"echo 'Reminder: prefer codebase-memory-mcp \
         search_graph/trace_path/get_code_snippet over grep/file search for code \
         discovery.' >&2\"}]}]}}",
    );
    assert_eq!(upsert_gemini_hooks(&path), Ok(()));
    let data = read(&path);
    assert!(!data.contains("google_search|read_file|grep_search"));
    assert!(data.contains("codebase-memory-mcp"));
}

// C: cli_remove_gemini_hooks
#[test]
fn remove_gemini_hooks_after_install() {
    let scratch = Scratch::new("gemini-remove");
    let path = scratch.path("settings.json");
    assert_eq!(upsert_gemini_hooks(&path), Ok(()));
    assert_eq!(remove_gemini_hooks(&path), Ok(()));
    assert!(!read(&path).contains("codebase-memory-mcp"));
}

// C: cli_tool_hooks_preserve_foreign_same_matcher (Gemini half)
#[test]
fn gemini_tool_hooks_preserve_foreign_same_matcher() {
    let scratch = Scratch::new("gemini-foreign-matcher");
    let path = scratch.write(
        "gemini.json",
        "{\"hooks\":{\"BeforeTool\":[{\
         \"matcher\":\"google_web_search|grep_search\",\
         \"hooks\":[{\"type\":\"command\",\
         \"command\":\"echo user-gemini-tool-hook\"}]}]}}\n",
    );
    assert_eq!(upsert_gemini_hooks(&path), Ok(()));
    let installed = read(&path);
    assert!(installed.contains("user-gemini-tool-hook"));
    assert!(installed.contains("codebase-memory-mcp search_graph"));

    assert_eq!(remove_gemini_hooks(&path), Ok(()));
    let removed = read(&path);
    assert!(removed.contains("user-gemini-tool-hook"));
    assert!(!removed.contains("codebase-memory-mcp search_graph"));
}

// C: cli_hook_ownership_requires_exact_command_identity (Gemini half)
#[test]
fn gemini_hook_ownership_requires_exact_command_identity() {
    let scratch = Scratch::new("gemini-exact-owner");
    let path = scratch.write(
        "settings.json",
        "{\"hooks\":{\
         \"BeforeTool\":[{\"matcher\":\"google_web_search|grep_search\",\"hooks\":[{\
         \"type\":\"command\",\"command\":\"echo codebase-memory-mcp search_graph \
         user-owned-gemini\"}]}]}}\n",
    );
    assert_eq!(upsert_gemini_hooks(&path), Ok(()));
    let installed = read(&path);
    assert!(installed.contains("user-owned-gemini"));
    assert_eq!(count(&installed, "codebase-memory-mcp search_graph"), 2);

    assert_eq!(remove_gemini_hooks(&path), Ok(()));
    let removed = read(&path);
    assert!(removed.contains("user-owned-gemini"));
    assert_eq!(count(&removed, "codebase-memory-mcp search_graph"), 1);
}

// C: cli_gemini_session_hook_uses_json_for_all_sources and
// cli_gemini_session_hook_parity
#[test]
fn gemini_session_hook_covers_every_source_with_json() {
    let scratch = Scratch::new("gemini-session");
    let path = scratch.path("settings.json");
    assert_eq!(upsert_gemini_session_hooks(&path), Ok(()));
    let data = read(&path);
    assert!(data.contains("SessionStart"));
    assert!(data.contains("search_graph"));
    for matcher in ["startup", "resume", "clear"] {
        assert!(data.contains(&format!("\"matcher\": \"{matcher}\"")));
    }
    assert!(!data.contains("startup|resume|clear"));
    assert!(data.contains("hookSpecificOutput"));
    assert!(data.contains("additionalContext"));
    assert_eq!(count(&data, "\"timeout\": 5000"), 3);

    assert_eq!(remove_gemini_session_hooks(&path), Ok(()));
    assert!(!read(&path).contains("SessionStart"));
}

// C: cli_gemini_hook_upgrade_migrates_released_exact_commands
#[test]
fn gemini_hook_upgrade_migrates_released_exact_commands() {
    let scratch = Scratch::new("gemini-upgrade");
    for legacy_command in GEMINI_RELEASED_HOOK_COMMANDS {
        let legacy = format!(
            "{{\"hooks\":{{\
             \"BeforeTool\":[{{\"matcher\":\"google_search|grep_search\",\"hooks\":[{{\
             \"type\":\"command\",\"command\":\"{legacy_command}\"}}]}}],\
             \"SessionStart\":[{{\"matcher\":\"startup\",\"hooks\":[{{\
             \"type\":\"command\",\"command\":\"echo \\\"Code discovery: prefer \
             codebase-memory-mcp (search_graph, trace_path, get_code_snippet, query_graph, \
             search_code) over grep/file-read; run index_repository first if the project is \
             not indexed.\\\"\"}}]}}]}}}}\n"
        );
        let path = scratch.write("settings.json", &legacy);
        assert_eq!(upsert_gemini_hooks(&path), Ok(()));
        assert_eq!(upsert_gemini_session_hooks(&path), Ok(()));
        let upgraded = read(&path);
        assert!(!upgraded.contains(legacy_command));
        assert!(
            !upgraded.contains("grep/file-read; run index_repository first")
        );
        assert_eq!(count(&upgraded, "hookEventName:'BeforeTool'"), 1);
        assert_eq!(count(&upgraded, "hookEventName:'SessionStart'"), 3);

        scratch.write("settings.json", &legacy);
        assert_eq!(remove_gemini_hooks(&path), Ok(()));
        assert_eq!(remove_gemini_session_hooks(&path), Ok(()));
        let removed = read(&path);
        assert!(!removed.contains(legacy_command));
        assert!(!removed.contains("grep/file-read; run index_repository first"));
    }
}

#[test]
fn gemini_session_upsert_replaces_the_combined_matcher_entry() {
    let scratch = Scratch::new("gemini-combined");
    let path = scratch.write(
        "settings.json",
        &format!(
            "{{\"hooks\":{{\"SessionStart\":[{{\
             \"matcher\":\"startup|resume|clear|compact\",\"hooks\":[{{\
             \"type\":\"command\",\"command\":{}}}]}}]}}}}",
            String::from_utf8(
                Node::str(GEMINI_SESSION_COMMAND).pretty().unwrap()
            )
            .unwrap()
        ),
    );
    assert_eq!(upsert_gemini_session_hooks(&path), Ok(()));
    let data = read(&path);
    assert!(!data.contains("startup|resume|clear"));
    assert_eq!(count(&data, "hookEventName:'SessionStart'"), 3);
}

#[test]
fn gemini_coverage_hook_runs_after_read_file() {
    let scratch = Scratch::new("gemini-coverage");
    let path = scratch.path("settings.json");
    assert_eq!(upsert_gemini_coverage_hook(&path, BINARY), Ok(()));
    let command = "'/opt/codebase-memory-mcp' hook-augment --dialect gemini";
    let data = read(&path);
    assert_eq!(count_hook_command(&data, "AfterTool", command), 1);
    assert_eq!(hooks_of(&data, "AfterTool", Some("read_file")).len(), 1);
    assert!(data.contains("\"timeout\": 5000"));
    assert_eq!(remove_gemini_coverage_hook(&path, BINARY), Ok(()));
    assert!(!read(&path).contains("AfterTool"));
    assert_eq!(
        upsert_gemini_coverage_hook(&path, "/bad\npath"),
        Err(HookError)
    );
}

// C: cli_qoder_migrates_user_prompt_hook_to_lifecycle_and_read
#[cfg(not(windows))]
#[test]
fn qoder_migrates_user_prompt_hook_to_lifecycle_and_read() {
    let scratch = Scratch::new("qoder-migrate");
    let hook = build_qoder_hook_command(BINARY, false).unwrap();
    let path = scratch.write(
        "settings.json",
        &format!(
            "{{\"hooks\":{{\"UserPromptSubmit\":[{{\"hooks\":[{{\"type\":\"command\",\
             \"command\":\"{}\"}}]}}]}}}}",
            hook.command
        ),
    );
    assert_eq!(upsert_qoder_context_hook(&path, BINARY), Ok(()));
    let upgraded = read(&path);
    assert!(!upgraded.contains("UserPromptSubmit"));
    assert!(upgraded.contains("SessionStart"));
    assert!(upgraded.contains("SubagentStart"));
    assert!(upgraded.contains("PostToolUse"));
    assert!(upgraded.contains("\"matcher\": \"Read\""));
    assert!(
        upgraded.contains("\"matcher\": \"startup|resume|clear|compact|new\"")
    );
    assert!(!upgraded.contains("\"shell\""));
    assert_eq!(count(&upgraded, "\"timeout\": 5"), 3);

    assert_eq!(remove_qoder_context_hook(&path, BINARY), Ok(()));
    assert!(!read(&path).contains("--dialect qoder"));
}

// C: cli_qwen_windows_hook_command_uses_powershell_schema (settings half)
#[test]
fn qwen_windows_hooks_use_the_powershell_schema() {
    let scratch = Scratch::new("qwen-windows");
    let path = scratch.path("settings.json");
    let binary = "C:\\Program Files\\codebase-memory-mcp.exe";
    assert_eq!(upsert_qwen_lifecycle_hooks(&path, binary, true), Ok(()));
    let data = read(&path);
    assert_eq!(count(&data, "\"shell\": \"powershell\""), 3);
    assert!(!data.contains("\"command_windows\""));
    for expected in ["SessionStart", "SubagentStart", "PostToolUse", "ReadFile"]
    {
        assert!(data.contains(expected), "{expected}");
    }
    assert_eq!(remove_qwen_lifecycle_hooks(&path, binary, true), Ok(()));
    assert!(!read(&path).contains("hook-augment"));
}

#[test]
fn qwen_posix_hooks_replace_the_dialectless_command() {
    let scratch = Scratch::new("qwen-posix");
    let path = scratch.path("settings.json");
    let released = "'/opt/codebase-memory-mcp' hook-augment";
    assert_eq!(
        upsert_paired_lifecycle_hooks_json(&path, released, None, None, 5000),
        Ok(())
    );
    assert_eq!(upsert_qwen_lifecycle_hooks(&path, BINARY, false), Ok(()));
    let data = read(&path);
    let command = format!("{released} --dialect qwen");
    for event in ["SessionStart", "SubagentStart", "PostToolUse"] {
        assert_eq!(count_hook_command(&data, event, released), 0);
        assert_eq!(count_hook_command(&data, event, &command), 1);
    }
    assert!(!data.contains("\"shell\""));
    assert_eq!(count(&data, "\"timeout\": 5000"), 3);
    assert_eq!(remove_qwen_lifecycle_hooks(&path, BINARY, false), Ok(()));
    assert!(!read(&path).contains("hook-augment"));
}

// C: cli_codex_pretooluse_hook_lifecycle, at hook level.
#[test]
fn codex_pretool_and_lifecycle_hooks_touch_only_their_command() {
    let scratch = Scratch::new("codex-hooks");
    let path = scratch.write(
        "hooks.json",
        "{\"hooks\":{\"PreToolUse\":[{\"matcher\":\"Bash\",\"hooks\":[{\
         \"type\":\"command\",\"command\":\"echo user-bash-hook\"}]}]}}",
    );
    let command = "'/opt/codebase-memory-mcp' hook-augment";
    let windows = "& 'C:\\mori.exe' hook-augment";
    for _ in 0..2 {
        assert_eq!(
            upsert_codex_pretool_hooks_json(&path, command, Some(windows)),
            Ok(())
        );
        assert_eq!(
            upsert_paired_lifecycle_hooks_json(
                &path,
                command,
                Some(windows),
                None,
                5
            ),
            Ok(())
        );
    }
    let data = read(&path);
    assert_eq!(count_hook_command(&data, "PreToolUse", command), 1);
    assert_eq!(
        count_hook_command(&data, "PreToolUse", "echo user-bash-hook"),
        1
    );
    assert_eq!(count_hook_command(&data, "SessionStart", command), 1);
    assert_eq!(count_hook_command(&data, "SubagentStart", command), 1);
    assert_eq!(count(&data, "\"command_windows\""), 3);
    assert_eq!(
        hooks_of(&data, "SessionStart", Some("startup|resume|clear|compact"))
            .len(),
        1
    );

    assert_eq!(remove_codex_pretool_hooks_json(&path, command), Ok(()));
    assert_eq!(remove_paired_lifecycle_hooks_json(&path, command), Ok(()));
    let data = read(&path);
    assert!(!data.contains("hook-augment"));
    assert_eq!(
        count_hook_command(&data, "PreToolUse", "echo user-bash-hook"),
        1
    );
}

// C: cli_registry_installs_gitlab_and_devin_lifecycle_context and
// cli_devin_does_not_duplicate_owned_claude_session_start, at hook level.
#[test]
fn gitlab_and_devin_hooks_have_no_matcher() {
    let scratch = Scratch::new("gitlab-devin");
    let gitlab = scratch.path("gitlab/hooks.json");
    assert_eq!(upsert_gitlab_session_hook(&gitlab, BINARY), Ok(()));
    let data = read(&gitlab);
    assert_eq!(
        count_hook_command(
            &data,
            "SessionStart",
            "'/opt/codebase-memory-mcp' hook-augment"
        ),
        1
    );
    assert!(!data.contains("matcher"));
    assert!(data.contains("\"timeout\": 5"));
    assert_eq!(remove_gitlab_session_hook(&gitlab, BINARY), Ok(()));
    assert!(!read(&gitlab).contains("SessionStart"));

    let devin = scratch.path("devin/config.json");
    let command = "'/opt/codebase-memory-mcp' hook-augment --dialect devin";
    assert_eq!(upsert_devin_context_hooks(&devin, BINARY, false), Ok(()));
    let data = read(&devin);
    assert_eq!(count_hook_command(&data, "SessionStart", command), 0);
    assert_eq!(count_hook_command(&data, "UserPromptSubmit", command), 1);
    assert_eq!(count_hook_command(&data, "PostCompaction", command), 1);

    assert_eq!(upsert_devin_context_hooks(&devin, BINARY, true), Ok(()));
    let data = read(&devin);
    assert_eq!(count(&data, command), 3);
    assert!(!data.contains("matcher"));

    assert_eq!(remove_devin_session_hook(&devin, BINARY), Ok(()));
    let data = read(&devin);
    assert_eq!(count_hook_command(&data, "SessionStart", command), 0);
    assert_eq!(count(&data, command), 2);

    assert_eq!(remove_devin_context_hooks(&devin, BINARY), Ok(()));
    assert!(!read(&devin).contains("hook-augment"));
}

#[test]
fn factory_hooks_replace_the_dialectless_session_command() {
    let scratch = Scratch::new("factory");
    let path = scratch.path("settings.json");
    let released = "'/opt/codebase-memory-mcp' hook-augment";
    let command = format!("{released} --dialect factory");
    assert_eq!(upsert_gitlab_session_hook(&path, BINARY), Ok(()));
    assert_eq!(upsert_factory_hooks(&path, BINARY), Ok(()));
    let data = read(&path);
    assert_eq!(count_hook_command(&data, "SessionStart", released), 0);
    assert_eq!(count_hook_command(&data, "SessionStart", &command), 1);
    assert_eq!(hooks_of(&data, "PostToolUse", Some("Read")).len(), 1);

    assert_eq!(upsert_gitlab_session_hook(&path, BINARY), Ok(()));
    assert_eq!(remove_factory_hooks(&path, BINARY), Ok(()));
    assert!(!read(&path).contains("hook-augment"));
}

// C: cli_augment_installs_session_context_and_subagent (settings half)
#[test]
fn augment_hooks_run_the_adapter_scripts() {
    let scratch = Scratch::new("augment");
    let path = scratch.path("settings.json");
    let session = "/home/u/.augment/hooks/codebase-memory-session.sh";
    let coverage = "/home/u/.augment/hooks/codebase-memory-coverage.sh";
    assert_eq!(upsert_augment_session_hook(&path, session), Ok(()));
    assert_eq!(upsert_augment_coverage_hook(&path, coverage), Ok(()));
    let data = read(&path);
    assert_eq!(count_hook_command(&data, "SessionStart", session), 1);
    assert_eq!(hooks_of(&data, "PostToolUse", Some("view")).len(), 1);
    assert_eq!(count(&data, "\"timeout\": 5000"), 2);

    assert_eq!(remove_augment_session_hook(&path, session), Ok(()));
    assert_eq!(remove_augment_coverage_hook(&path, coverage), Ok(()));
    let data = read(&path);
    assert!(!data.contains("SessionStart"));
    assert!(!data.contains("PostToolUse"));
}

#[test]
fn one_failed_edit_fails_the_group_after_the_others_ran() {
    let scratch = Scratch::new("group-failure");
    let path = scratch.write(
        "settings.json",
        "{\"hooks\":{\"SessionStart\":{},\"PostToolUse\":[]}}",
    );
    assert_eq!(upsert_factory_hooks(&path, BINARY), Err(HookError));
    assert_eq!(hooks_of(&read(&path), "PostToolUse", Some("Read")).len(), 1);
}

#[test]
fn kimi_block_and_hermes_item_have_the_installed_shape() {
    assert_eq!(
        kimi_hook_block("'/opt/mori' hook-augment --dialect kimi").as_deref(),
        Ok("[[hooks]]\nevent = \"UserPromptSubmit\"\n\
            command = \"'/opt/mori' hook-augment --dialect kimi\"\ntimeout = 5\n")
    );
    assert_eq!(
        hermes_hook_item("\"'/opt/mori' hook-augment --dialect hermes\"")
            .as_deref(),
        Ok("- id: \"codebase-memory-mcp\"\n  type: \"command\"\n  \
            command: \"'/opt/mori' hook-augment --dialect hermes\"\n")
    );
    assert_eq!(kimi_hook_block(&"x".repeat(BUF_8K)), Err(HookError));
}

#[test]
fn hermes_empty_sequence_check_reads_the_installed_layout_only() {
    for (document, empty) in [
        ("hooks:\n  pre_llm_call:\n", true),
        ("hooks:\n  pre_llm_call:", true),
        ("hooks:\r\n  pre_llm_call:  \r\n\r\nother: 1\r\n", true),
        (
            "a: 1\nhooks:\n  pre_llm_call:\n  post_llm_call:\n    - id: x\n",
            true,
        ),
        ("hooks:\n  pre_llm_call:\n    - id: \"other\"\n", false),
        ("hooks:\n  pre_llm_call:\n  # note\n", false),
        ("hooks:\n  pre_llm_call:\n\n   - id: x\n", false),
        ("hooks:\n  pre_llm_call: []\n", false),
        ("hooks:\n    pre_llm_call:\n", false),
        ("other:\n  pre_llm_call:\n", false),
        ("hooks:\nother:\n  pre_llm_call:\n", false),
        ("", false),
        ("hooks:\n", false),
    ] {
        assert_eq!(
            hermes_pre_llm_sequence_is_empty(document.as_bytes()),
            empty,
            "{document:?}"
        );
    }
}

// JSON cannot hold a script path that is not UTF-8, and the C write failed
// for one. Nothing is written, and a removal finds nothing to remove.
#[cfg(unix)]
#[test]
fn augment_hooks_refuse_a_script_path_that_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let scratch = Scratch::new("augment-bytes");
    let path = scratch.write("settings.json", "{}");
    let script =
        std::path::Path::new(std::ffi::OsStr::from_bytes(b"/h/\xff/session.sh"));
    assert_eq!(upsert_augment_session_hook(&path, script), Err(HookError));
    assert_eq!(upsert_augment_coverage_hook(&path, script), Err(HookError));
    assert_eq!(read(&path), "{}");
    assert_eq!(remove_augment_session_hook(&path, script), Ok(()));
    assert_eq!(remove_augment_coverage_hook(&path, script), Ok(()));
    assert!(!read(&path).contains("session.sh"));
}
