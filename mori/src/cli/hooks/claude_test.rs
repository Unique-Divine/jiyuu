use super::super::command::build_claude_hook_command;
use super::super::test_support::{
    Scratch, count, count_exec_hook, count_hook_command, read,
};
use super::*;

const UNSET: ClaudeContext<'static> = ClaudeContext {
    config_dir: None,
    previous_binary: None,
};
const GATE: &str = "cbm-code-discovery-gate";
const SUBAGENT: &str = "cbm-subagent-reminder";
const EXEC: &str = "hook-augment";

/// The seven exec-form hooks one binary owns across the four events.
fn count_owned_exec(settings: &str, binary: &str) -> usize {
    count_exec_hook(settings, "PreToolUse", HOOK_SEARCH_MATCHER, binary, EXEC)
        + count_exec_hook(
            settings,
            "PostToolUse",
            HOOK_READ_MATCHER,
            binary,
            EXEC,
        )
        + count_exec_hook(settings, "SubagentStart", "*", binary, EXEC)
        + SESSION_MATCHERS
            .iter()
            .map(|matcher| {
                count_exec_hook(settings, "SessionStart", matcher, binary, EXEC)
            })
            .sum::<usize>()
}

fn upsert_all(
    context: &ClaudeContext<'_>,
    settings: &str,
    binary: Option<&str>,
) -> HookResult {
    upsert_claude_hooks(context, settings, binary)?;
    upsert_session_hooks(context, settings, binary)?;
    upsert_claude_subagent_hooks(context, settings, binary)
}

fn remove_all(
    context: &ClaudeContext<'_>,
    settings: &str,
    binary: Option<&str>,
) -> HookResult {
    remove_claude_hooks(context, settings, binary)?;
    remove_session_hooks(context, settings, binary)?;
    remove_claude_subagent_hooks(context, settings, binary)
}

// C: cli_upsert_claude_hook_fresh
#[test]
fn upsert_claude_hook_fresh() {
    let scratch = Scratch::new("claude-fresh");
    let path = scratch.path("settings.json");
    assert_eq!(upsert_claude_hooks(&UNSET, &path, None), Ok(()));
    let data = read(&path);
    assert!(data.contains("PreToolUse"));
    assert!(data.contains("PostToolUse"));
    assert!(data.contains("\"Grep|Glob|Bash\""));
    assert!(data.contains("\"Read|mcp__.*codebase-memory-mcp__.*\""));
    assert!(!data.contains("\"Grep|Glob|Read\""));
    assert_eq!(count(&data, GATE), 2);
    assert_eq!(count(&data, "\"timeout\": 5"), 2);
}

// C: cli_upsert_claude_hook_existing
#[test]
fn upsert_claude_hook_existing() {
    let scratch = Scratch::new("claude-existing");
    let path = scratch.write(
        "settings.json",
        "{\"hooks\":{\"PreToolUse\":[{\"matcher\":\"Bash\",\
         \"hooks\":[{\"type\":\"command\",\"command\":\"echo firewall\"}]}]}}",
    );
    assert_eq!(upsert_claude_hooks(&UNSET, &path, None), Ok(()));
    let data = read(&path);
    assert!(data.contains("\"Grep|Glob|Bash\""));
    assert!(data.contains("PostToolUse"));
    assert!(data.contains("\"Read|mcp__.*codebase-memory-mcp__.*\""));
    assert_eq!(count_hook_command(&data, "PreToolUse", "echo firewall"), 1);
}

// C: cli_upsert_claude_hook_replace
#[test]
fn upsert_claude_hook_replace() {
    let scratch = Scratch::new("claude-replace");
    let path = scratch.write(
        "settings.json",
        "{\"hooks\":{\"PreToolUse\":[{\"matcher\":\"Grep|Glob\",\
         \"hooks\":[{\"type\":\"command\",\
         \"command\":\"~/.claude/hooks/cbm-code-discovery-gate\"}]}]}}",
    );
    assert_eq!(upsert_claude_hooks(&UNSET, &path, None), Ok(()));
    let data = read(&path);
    assert!(!data.contains("\"Grep|Glob|Read\""));
    assert!(data.contains("\"Grep|Glob|Bash\""));
    assert!(!data.contains("\"Grep|Glob\""));
    assert!(data.contains("PostToolUse"));
    assert_eq!(count(&data, GATE), 2);
}

// C: cli_upsert_claude_hook_preserves_others
#[test]
fn upsert_claude_hook_preserves_others() {
    let scratch = Scratch::new("claude-others");
    let path = scratch.write(
        "settings.json",
        "{\"apiKey\":\"sk-123\",\
         \"hooks\":{\"PreToolUse\":[{\"matcher\":\"Bash\",\
         \"hooks\":[{\"type\":\"command\",\"command\":\"echo guard\"}]}]}}",
    );
    assert_eq!(upsert_claude_hooks(&UNSET, &path, None), Ok(()));
    let data = read(&path);
    assert!(data.contains("apiKey"));
    assert!(data.contains("sk-123"));
    assert!(data.contains("Bash"));
    assert!(data.contains("guard"));
}

// C: cli_remove_claude_hooks
#[test]
fn remove_claude_hooks_after_install() {
    let scratch = Scratch::new("claude-remove");
    let path = scratch.path("settings.json");
    assert_eq!(upsert_claude_hooks(&UNSET, &path, None), Ok(()));
    assert_eq!(remove_claude_hooks(&UNSET, &path, None), Ok(()));
    let data = read(&path);
    assert!(!data.contains("\"Grep|Glob|Bash\""));
    assert!(!data.contains("\"Grep|Glob\""));
    assert!(!data.contains(GATE));
}

// C: cli_tool_hooks_preserve_foreign_same_matcher (Claude half)
#[test]
fn tool_hooks_preserve_foreign_same_matcher() {
    let scratch = Scratch::new("claude-foreign-matcher");
    let path = scratch.write(
        "claude.json",
        "{\"hooks\":{\"PreToolUse\":[{\"matcher\":\"Grep|Glob|Read\",\
         \"hooks\":[{\"type\":\"command\",\
         \"command\":\"echo user-claude-tool-hook\"}]},\
         {\"matcher\":\"Grep|Glob|Read\",\"hooks\":[\
         {\"type\":\"command\",\"command\":\
         \"~/.claude/hooks/cbm-code-discovery-gate\"},\
         {\"type\":\"command\",\"command\":\
         \"echo user-claude-sibling\"}]}]}}\n",
    );
    assert_eq!(upsert_claude_hooks(&UNSET, &path, None), Ok(()));
    let installed = read(&path);
    assert!(installed.contains("user-claude-tool-hook"));
    assert!(installed.contains("user-claude-sibling"));
    assert!(installed.contains(GATE));

    assert_eq!(remove_claude_hooks(&UNSET, &path, None), Ok(()));
    let removed = read(&path);
    assert!(removed.contains("user-claude-tool-hook"));
    assert!(removed.contains("user-claude-sibling"));
    assert!(!removed.contains(GATE));
}

// C: cli_hook_ownership_requires_exact_command_identity (Claude half)
#[test]
fn hook_ownership_requires_exact_command_identity() {
    let scratch = Scratch::new("claude-exact-owner");
    let path = scratch.write(
        ".claude/settings.json",
        "{\"hooks\":{\
         \"PreToolUse\":[{\"matcher\":\"Grep|Glob|Read\",\"hooks\":[{\
         \"type\":\"command\",\"command\":\"echo cbm-code-discovery-gate \
         user-owned-claude\"}]}]}}\n",
    );
    assert_eq!(upsert_claude_hooks(&UNSET, &path, None), Ok(()));
    let installed = read(&path);
    assert!(installed.contains("user-owned-claude"));
    assert_eq!(count(&installed, GATE), 3);

    assert_eq!(remove_claude_hooks(&UNSET, &path, None), Ok(()));
    let removed = read(&path);
    assert!(removed.contains("user-owned-claude"));
    assert_eq!(count(&removed, GATE), 1);
}

// C: cli_claude_subagent_hook
#[test]
fn claude_subagent_hook() {
    let scratch = Scratch::new("claude-subagent");
    let path = scratch.path("settings.json");
    assert_eq!(upsert_claude_subagent_hooks(&UNSET, &path, None), Ok(()));
    let data = read(&path);
    assert!(data.contains("SubagentStart"));
    assert!(data.contains("\"*\""));
    assert!(data.contains(SUBAGENT));

    assert_eq!(upsert_claude_subagent_hooks(&UNSET, &path, None), Ok(()));
    assert_eq!(count(&read(&path), SUBAGENT), 1);

    assert_eq!(remove_claude_subagent_hooks(&UNSET, &path, None), Ok(()));
    assert!(!read(&path).contains("SubagentStart"));
}

// C: cli_claude_hook_mutation_converges_mixed_owned_duplicates
#[cfg(not(windows))]
#[test]
fn claude_hook_mutation_converges_mixed_owned_duplicates() {
    let scratch = Scratch::new("claude-duplicates");
    let config_dir = scratch.path(".claude");
    let context = ClaudeContext {
        config_dir: Some(config_dir.as_ref()),
        previous_binary: None,
    };
    let current = build_claude_hook_command(
        SUBAGENT,
        context.config_dir.and_then(std::ffi::OsStr::to_str),
        false,
    )
    .unwrap();
    let released = format!("{config_dir}/hooks/{SUBAGENT}");
    let original = format!(
        "{{\"hooks\":{{\"SubagentStart\":[\
         {{\"matcher\":\"*\",\"hooks\":[{{\"type\":\"command\",\"command\":\"{current}\"}}]}},\
         {{\"matcher\":\"*\",\"hooks\":[{{\"type\":\"command\",\"command\":\"{released}\"}}]}},\
         {{\"matcher\":\"*\",\"hooks\":[{{\"type\":\"command\",\
         \"command\":\"echo user-subagent-hook\"}}]}}]}}}}\n"
    );

    let path = scratch.write(".claude/settings.json", &original);
    assert_eq!(upsert_claude_subagent_hooks(&context, &path, None), Ok(()));
    let after_upsert = read(&path);
    assert_eq!(count(&after_upsert, SUBAGENT), 1);
    assert!(after_upsert.contains("echo user-subagent-hook"));

    scratch.write(".claude/settings.json", &original);
    assert_eq!(remove_claude_subagent_hooks(&context, &path, None), Ok(()));
    let after_remove = read(&path);
    assert!(!after_remove.contains(SUBAGENT));
    assert!(after_remove.contains("echo user-subagent-hook"));
}

// C: cli_claude_subagent_hook_preserves_user_entry
#[test]
fn claude_subagent_hook_preserves_user_entry() {
    let scratch = Scratch::new("claude-subuser");
    let path = scratch.write(
        "settings.json",
        "{\"hooks\":{\"SubagentStart\":[{\"matcher\":\"*\",\
         \"hooks\":[{\"type\":\"command\",\"command\":\"echo user-subagent-hook\"}]}]}}",
    );
    assert_eq!(upsert_claude_subagent_hooks(&UNSET, &path, None), Ok(()));
    let data = read(&path);
    assert!(data.contains("echo user-subagent-hook"));
    assert!(data.contains(SUBAGENT));

    assert_eq!(remove_claude_subagent_hooks(&UNSET, &path, None), Ok(()));
    let data = read(&path);
    assert!(data.contains("echo user-subagent-hook"));
    assert!(!data.contains(SUBAGENT));
}

// C: cli_claude_session_hook_preserves_user_entry. The C test installs
// through cbm_install_agent_configs; this checks the hook call it reaches.
#[test]
fn claude_session_hook_preserves_user_entry() {
    let scratch = Scratch::new("claude-session-user");
    let path = scratch.write(
        ".claude/settings.json",
        "{\"hooks\":{\"SessionStart\":[{\"matcher\":\"startup\",\
         \"hooks\":[{\"type\":\"command\",\
         \"command\":\"echo user-session-hook\"}]}]}}\n",
    );
    let binary = "/usr/local/bin/codebase-memory-mcp";
    assert_eq!(upsert_session_hooks(&UNSET, &path, Some(binary)), Ok(()));
    let installed = read(&path);
    assert!(installed.contains("echo user-session-hook"));
    assert_eq!(
        count_exec_hook(&installed, "SessionStart", "startup", binary, EXEC),
        1
    );
}

// C: cli_claude_hooks_use_exec_form_across_shells_issue1733, at hook level.
#[test]
fn claude_hooks_use_exec_form_across_shells_issue1733() {
    let binary = "C:/Program Files/CBM & Tools/codebase-memory-mcp.exe";
    let foreign = "{\"hooks\":{\"SessionStart\":[{\"matcher\":\"resume\",\"hooks\":[{\
         \"type\":\"command\",\"command\":\"foreign-hook\",\"args\":[\"keep\"]}]}]}}";
    for custom in [false, true] {
        let scratch = Scratch::new("claude-exec");
        let config_dir = if custom {
            scratch.path("custom Claude & $(inert)!100%")
        } else {
            scratch.path(".claude")
        };
        let context = ClaudeContext {
            config_dir: custom.then_some(config_dir.as_ref()),
            previous_binary: None,
        };
        let path = format!("{config_dir}/settings.json");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(&path, foreign).unwrap();

        assert_eq!(upsert_all(&context, &path, Some(binary)), Ok(()));
        let settings = read(&path);
        assert_eq!(count_owned_exec(&settings, binary), 7);
        assert_eq!(
            count_exec_hook(
                &settings,
                "SessionStart",
                "resume",
                "foreign-hook",
                "keep"
            ),
            1
        );
        for shell_form in ["cmd.exe", "cbm-session-reminder", SUBAGENT, GATE] {
            assert!(!settings.contains(shell_form), "{shell_form}");
        }
    }
}

// C: cli_claude_exec_hooks_custom_dir_uninstall_issue1733, at hook level.
#[test]
fn claude_exec_hooks_uninstall_removes_seven_and_keeps_foreign() {
    let scratch = Scratch::new("claude-exec-uninstall");
    let binary = scratch.path("custom CBM & bin/codebase-memory-mcp");
    let path = scratch.write(
        ".claude/settings.json",
        "{\"hooks\":{\"SessionStart\":[{\"matcher\":\"resume\",\"hooks\":[{\
         \"type\":\"command\",\"command\":\"foreign-hook\",\"args\":[\"keep\"]}]}]}}",
    );
    assert_eq!(upsert_all(&UNSET, &path, Some(&binary)), Ok(()));
    assert_eq!(count_owned_exec(&read(&path), &binary), 7);

    assert_eq!(remove_all(&UNSET, &path, Some(&binary)), Ok(()));
    let uninstalled = read(&path);
    assert_eq!(count(&uninstalled, "\"hook-augment\""), 0);
    assert_eq!(
        count_exec_hook(
            &uninstalled,
            "SessionStart",
            "resume",
            "foreign-hook",
            "keep"
        ),
        1
    );
}

// C: cli_claude_post_hook_matcher_migrates_from_read, at hook level.
#[test]
fn claude_post_hook_matcher_migrates_from_read() {
    let scratch = Scratch::new("claude-read-matcher");
    let binary = scratch.path("bin/codebase-memory-mcp");
    let path = scratch.path(".claude/settings.json");
    let to_read_matcher = || {
        let text = read(&path);
        assert!(text.contains(HOOK_READ_MATCHER));
        std::fs::write(&path, text.replacen(HOOK_READ_MATCHER, "Read", 1))
            .unwrap();
    };
    for _round in 0..2 {
        assert_eq!(upsert_claude_hooks(&UNSET, &path, Some(&binary)), Ok(()));
        let settings = read(&path);
        assert_eq!(
            count_exec_hook(
                &settings,
                "PostToolUse",
                HOOK_READ_MATCHER,
                &binary,
                EXEC
            ),
            1
        );
        assert_eq!(
            count_exec_hook(&settings, "PostToolUse", "Read", &binary, EXEC),
            0
        );
        to_read_matcher();
    }
    assert_eq!(remove_claude_hooks(&UNSET, &path, Some(&binary)), Ok(()));
    assert_eq!(count(&read(&path), "\"hook-augment\""), 0);
}

// C: cli_claude_lifecycle_hooks_delegate_to_augmenter and
// cli_upgrade_migrates_released_claude_hook_scripts (settings half): script
// commands of every earlier spelling become one exec-form hook. The
// spellings it writes and counts are the POSIX ones.
#[cfg(unix)]
#[test]
fn script_form_hooks_converge_on_exec_form() {
    let scratch = Scratch::new("claude-converge");
    let binary = "/opt/codebase-memory-mcp";
    let path = scratch.path("settings.json");
    assert_eq!(upsert_all(&UNSET, &path, None), Ok(()));
    let script_form = read(&path);
    assert_eq!(count(&script_form, "$HOME/.claude/hooks/"), 7);

    // Add the unquoted released spelling next to the current one.
    assert_eq!(
        upsert_hooks_json(&HookUpsert {
            settings_path: path.as_ref(),
            hook_event: "SessionStart",
            matcher: Some("startup"),
            command: "~/.claude/hooks/cbm-session-reminder",
            match_command: Some("not installed"),
            ..HookUpsert::default()
        }),
        Ok(())
    );
    assert_eq!(upsert_all(&UNSET, &path, Some(binary)), Ok(()));
    let settings = read(&path);
    assert_eq!(count_owned_exec(&settings, binary), 7);
    for script in [GATE, "cbm-session-reminder", SUBAGENT] {
        assert!(!settings.contains(script), "{script}");
    }
}

#[test]
fn upsert_removes_the_exec_hooks_of_the_binary_being_replaced() {
    let scratch = Scratch::new("claude-previous");
    let (old, new) = ("/old/bin/mori", "/new/bin/mori");
    let path = scratch.path("settings.json");
    assert_eq!(upsert_all(&UNSET, &path, Some(old)), Ok(()));

    // Without the previous binary the old hooks are foreign and stay.
    assert_eq!(upsert_all(&UNSET, &path, Some(new)), Ok(()));
    assert_eq!(count_owned_exec(&read(&path), old), 7);
    assert_eq!(count_owned_exec(&read(&path), new), 7);

    let replacing = ClaudeContext {
        config_dir: None,
        previous_binary: Some(old),
    };
    assert_eq!(upsert_all(&replacing, &path, Some(new)), Ok(()));
    assert_eq!(count_owned_exec(&read(&path), old), 0);
    assert_eq!(count_owned_exec(&read(&path), new), 7);

    // Replacing a binary with itself removes nothing first.
    let same = ClaudeContext {
        config_dir: None,
        previous_binary: Some(new),
    };
    assert_eq!(upsert_all(&same, &path, Some(new)), Ok(()));
    assert_eq!(count_owned_exec(&read(&path), new), 7);
}

#[test]
fn claude_hooks_fail_when_a_command_cannot_be_built() {
    let scratch = Scratch::new("claude-bad-dir");
    let path = scratch.path("settings.json");
    let context = ClaudeContext {
        config_dir: Some("/bad\ndir".as_ref()),
        previous_binary: None,
    };
    assert_eq!(upsert_claude_hooks(&context, &path, None), Err(HookError));
    assert_eq!(remove_session_hooks(&context, &path, None), Err(HookError));
    assert!(!std::path::Path::new(&path).exists());
}

#[test]
fn complete_session_hooks_need_all_four_current_entries() {
    let scratch = Scratch::new("claude-complete");
    let home = scratch.path("");
    let home = home.trim_end_matches(['/', '\\']);
    let path = scratch.path(".claude/settings.json");
    let binary = "/opt/codebase-memory-mcp";
    assert!(!has_complete_claude_session_hooks(
        &UNSET,
        home,
        Some(binary)
    ));

    assert_eq!(upsert_session_hooks(&UNSET, &path, Some(binary)), Ok(()));
    assert!(has_complete_claude_session_hooks(
        &UNSET,
        home,
        Some(binary)
    ));
    // The script form is a different registration.
    assert!(!has_complete_claude_session_hooks(&UNSET, home, None));
    assert!(!has_complete_claude_session_hooks(
        &UNSET,
        home,
        Some("/other")
    ));
    assert!(!has_complete_claude_session_hooks(&UNSET, "", Some(binary)));

    let complete = read(&path);
    for broken in [
        complete.replacen("\"timeout\": 5", "\"timeout\": 6", 1),
        complete.replacen("\"compact\"", "\"compacted\"", 1),
        complete.replacen("\"hook-augment\"", "\"hook-augment\", \"x\"", 1),
        "{ not json".to_owned(),
    ] {
        std::fs::write(&path, broken).unwrap();
        assert!(!has_complete_claude_session_hooks(
            &UNSET,
            home,
            Some(binary)
        ));
    }

    std::fs::remove_file(&path).unwrap();
    assert_eq!(upsert_session_hooks(&UNSET, &path, None), Ok(()));
    assert!(has_complete_claude_session_hooks(&UNSET, home, None));
    assert!(!has_complete_claude_session_hooks(
        &UNSET,
        home,
        Some(binary)
    ));

    // A custom config dir moves the settings file.
    let custom = ClaudeContext {
        config_dir: Some(home.as_ref()),
        previous_binary: None,
    };
    assert!(!has_complete_claude_session_hooks(&custom, home, None));
}
