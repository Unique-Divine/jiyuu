//! Whole install and uninstall passes for the Codex skill and its
//! preflight, and the pass halves of the Qoder, Qwen, Copilot and Windows
//! Claude Code hook tests.

#[cfg(not(windows))]
use super::Engine;
use crate::client_config::{
    RELEASED_SKILL_CONTENTS, SKILL_COUNT, SKILLS, build_copilot_hook_manifest,
    install_skills,
};
use crate::hooks::build_qoder_hook_command;
use crate::install::engine::sandbox::{
    install, install_with, isolated, plan_json, read, uninstall, write,
};
use std::path::Path;

const BINARY: &str = "/opt/codebase-memory-mcp";
const FOREIGN_LEGACY: &str =
    "---\nname: codebase-memory\n---\nUser-owned legacy skill.\n";
const FOREIGN_CANONICAL: &str =
    "---\nname: codebase-memory\n---\nUser-owned canonical skill.\n";

fn skill() -> &'static str {
    SKILLS[0].content
}

fn canonical_file(home: &str) -> String {
    format!("{home}/.agents/skills/codebase-memory/SKILL.md")
}

/// The binary `mori uninstall` derives from the home directory.
fn installed_binary(home: &str) -> String {
    let exe = if cfg!(windows) { ".exe" } else { "" };
    format!("{home}/.local/bin/codebase-memory-mcp{exe}")
}

// C: cli_codex_skill_migrates_owned_legacy_to_agents_root
#[test]
fn owned_legacy_codex_skill_migrates_to_the_agents_root() {
    isolated(&[("CODEX_HOME", "{home}/vendor-codex")], |home| {
        let legacy_root = format!("{home}/vendor-codex/skills");
        let legacy = format!("{legacy_root}/codebase-memory/SKILL.md");
        let sibling = format!("{legacy_root}/codebase-memory/notes.md");
        let canonical = canonical_file(home);
        assert_eq!(install_skills(&legacy_root, false, false), SKILL_COUNT);
        write(&sibling, "user notes\n");

        let dry = install(home, BINARY, false, true);
        assert!(dry.ok, "{}{}", dry.out, dry.err);
        assert!(!Path::new(&canonical).exists());
        assert_eq!(read(&legacy), skill());

        let plan = plan_json(home, BINARY).unwrap();
        for expected in [
            canonical.as_str(),
            legacy.as_str(),
            "cleanup_actions_planned",
            "remove_owned_legacy_copy_if_migrated",
        ] {
            assert!(plan.contains(expected), "{expected}\n{plan}");
        }
        assert!(!Path::new(&canonical).exists());
        assert_eq!(read(&legacy), skill());

        let pass = install(home, BINARY, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert_eq!(read(&canonical), skill());
        assert!(!Path::new(&legacy).exists());
        assert_eq!(read(&sibling), "user notes\n");
    });
}

// C: cli_codex_skill_migrates_every_released_legacy_payload
#[test]
fn every_released_codex_skill_payload_migrates_from_both_roots() {
    isolated(&[("CODEX_HOME", "{home}/.codex")], |home| {
        let legacy = format!("{home}/.codex/skills/codebase-memory/SKILL.md");
        let canonical = canonical_file(home);
        let codex =
            || install_with(home, BINARY, false, false, Some("codex"), true);
        assert_eq!(RELEASED_SKILL_CONTENTS.len(), 4);
        for released in RELEASED_SKILL_CONTENTS {
            write(&legacy, released);
            let _ = std::fs::remove_file(&canonical);
            let pass = codex();
            assert!(pass.ok, "{}{}", pass.out, pass.err);
            assert_eq!(read(&canonical), skill());
            assert!(!Path::new(&legacy).exists());

            write(&canonical, released);
            let pass = codex();
            assert!(pass.ok, "{}{}", pass.out, pass.err);
            assert_eq!(read(&canonical), skill());
        }
    });
}

// C: cli_codex_foreign_legacy_does_not_block_shared_clients
#[test]
fn foreign_legacy_codex_skill_does_not_block_a_shared_client() {
    isolated(&[("CODEX_HOME", "{home}/.codex")], |home| {
        let legacy = format!("{home}/.codex/skills/codebase-memory/SKILL.md");
        let canonical = canonical_file(home);
        write(&legacy, FOREIGN_LEGACY);
        std::fs::create_dir_all(format!("{home}/.openhands")).unwrap();

        let plan = plan_json(home, BINARY).unwrap();
        assert!(plan.contains(&canonical), "{plan}");
        assert!(!plan.contains("remove_owned_legacy_copy_if_migrated"));
        for _ in 0..2 {
            let pass = install(home, BINARY, false, false);
            assert!(pass.ok, "{}{}", pass.out, pass.err);
        }
        assert_eq!(read(&legacy), FOREIGN_LEGACY);
        assert_eq!(read(&canonical), skill());
    });
}

// C: cli_codex_skill_preserves_foreign_legacy_until_force
#[test]
fn foreign_legacy_codex_skill_is_kept_until_force() {
    isolated(&[("CODEX_HOME", "{home}/vendor-codex")], |home| {
        let legacy_dir = format!("{home}/vendor-codex/skills/codebase-memory");
        let legacy = format!("{legacy_dir}/SKILL.md");
        let sibling = format!("{legacy_dir}/user.txt");
        let canonical = canonical_file(home);
        write(&legacy, FOREIGN_LEGACY);
        write(&sibling, "keep\n");

        let pass = install_with(home, BINARY, false, false, Some("codex"), true);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert_eq!(read(&legacy), FOREIGN_LEGACY);
        assert!(!Path::new(&canonical).exists());

        let pass = install_with(home, BINARY, true, false, Some("codex"), true);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert_eq!(read(&canonical), skill());
        assert!(!Path::new(&legacy).exists());
        assert_eq!(read(&sibling), "keep\n");
    });
}

// C: cli_codex_skill_preserves_foreign_canonical_and_owned_legacy
#[test]
fn foreign_canonical_skill_and_owned_legacy_are_kept_until_force() {
    isolated(&[("CODEX_HOME", "{home}/vendor-codex")], |home| {
        let legacy_root = format!("{home}/vendor-codex/skills");
        let legacy = format!("{legacy_root}/codebase-memory/SKILL.md");
        let canonical = canonical_file(home);
        assert_eq!(install_skills(&legacy_root, false, false), SKILL_COUNT);
        write(&canonical, FOREIGN_CANONICAL);

        let pass = install(home, BINARY, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert_eq!(read(&canonical), FOREIGN_CANONICAL);
        assert_eq!(read(&legacy), skill());

        let pass = install(home, BINARY, true, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert_eq!(read(&canonical), skill());
        assert!(!Path::new(&legacy).exists());
    });
}

// C: cli_codex_skill_failed_destination_preserves_owned_legacy
#[test]
fn a_blocked_canonical_path_fails_and_keeps_the_owned_legacy_skill() {
    isolated(&[("CODEX_HOME", "{home}/vendor-codex")], |home| {
        let legacy_root = format!("{home}/vendor-codex/skills");
        let legacy = format!("{legacy_root}/codebase-memory/SKILL.md");
        // A file where the canonical skill directory belongs.
        let blocked = format!("{home}/.agents/skills/codebase-memory");
        assert_eq!(install_skills(&legacy_root, false, false), SKILL_COUNT);
        write(&blocked, "not a directory\n");

        let pass = install(home, BINARY, false, false);
        assert!(!pass.ok, "{}{}", pass.out, pass.err);
        assert_eq!(read(&blocked), "not a directory\n");
        assert_eq!(read(&legacy), skill());
    });
}

// C: cli_codex_skill_uninstall_cleans_both_owned_locations
#[test]
fn uninstall_removes_owned_codex_skills_and_keeps_a_foreign_one() {
    isolated(&[], |home| {
        let canonical_root = format!("{home}/.agents/skills");
        let legacy_root = format!("{home}/.codex/skills");
        let canonical = canonical_file(home);
        let legacy = format!("{legacy_root}/codebase-memory/SKILL.md");
        let binary = installed_binary(home);
        let seed = || {
            write(&binary, "installed binary\n");
            for root in [&canonical_root, &legacy_root] {
                assert_eq!(install_skills(root, false, false), SKILL_COUNT);
            }
        };

        seed();
        let pass = uninstall(home, &binary, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert!(!Path::new(&canonical).exists());
        assert!(!Path::new(&legacy).exists());

        seed();
        write(&canonical, FOREIGN_CANONICAL);
        let pass = uninstall(home, &binary, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert_eq!(read(&canonical), FOREIGN_CANONICAL);
        assert!(!Path::new(&legacy).exists());
    });
}

// C: cli_codex_skill_deduplicates_agents_codex_home
#[test]
fn codex_home_at_the_agents_root_is_one_skill_root() {
    isolated(&[("CODEX_HOME", "{home}/.agents")], |home| {
        std::fs::create_dir_all(format!("{home}/.agents")).unwrap();
        let pass = install(home, BINARY, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert_eq!(read(&canonical_file(home)), skill());
        let plan = plan_json(home, BINARY).unwrap();
        assert!(!plan.contains("remove_owned_legacy_copy_if_migrated"));
    });
}

#[cfg(not(windows))]
struct SharedOutput<'a>(&'a std::cell::RefCell<Vec<u8>>);

#[cfg(not(windows))]
impl std::io::Write for SharedOutput<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// C: cli_codex_preflight_reports_heading_and_reason
#[cfg(not(windows))]
#[test]
fn codex_preflight_refusal_reports_its_heading_and_reason() {
    isolated(&[], |home| {
        let config = format!("{home}/.codex/config.toml");
        let legacy_root = format!("{home}/.codex/skills");
        let legacy = format!("{legacy_root}/codebase-memory/SKILL.md");
        // One hook entry holding both our command and a foreign one.
        let ambiguous = "[hooks]\nSessionStart = [{ matcher = \
            'startup|resume|clear|compact', hooks = [\
            { type = 'command', command = 'codebase-memory-mcp hook-augment' }, \
            { type = 'command', command = 'foreign' }] }]\n";
        write(&config, ambiguous);
        assert_eq!(install_skills(&legacy_root, false, false), SKILL_COUNT);

        let output = std::cell::RefCell::new(Vec::new());
        let mut out = SharedOutput(&output);
        let mut err = SharedOutput(&output);
        let mut engine = Engine::new(&mut out, &mut err);
        engine.selection = Some("codex".to_owned());
        engine.hooks = true;
        assert!(!engine.install_agent_configs(
            home.as_ref(),
            BINARY,
            false,
            false
        ));
        assert_eq!(read(&config), ambiguous);
        assert_eq!(
            read(&format!("{home}/.codex/AGENTS.md")),
            "<!-- codebase-memory-mcp:start -->\n\
             For structural codebase exploration, use the installed \
             `codebase-memory` skill.\n\
             <!-- codebase-memory-mcp:end -->\n"
        );
        assert!(!Path::new(&canonical_file(home)).exists());
        assert_eq!(read(&legacy), skill());
        let combined = String::from_utf8(output.into_inner()).unwrap();
        assert!(
            combined.contains("Codex CLI:\nerror: agent_config agent=Codex CLI op=hook_preflight path="),
            "{combined}"
        );
        assert!(combined.contains("reason=ambiguous_hook_ownership"));
    });
}

// C: cli_qoder_migrates_user_prompt_hook_to_lifecycle_and_read
#[cfg(not(windows))]
#[test]
fn qoder_pass_migrates_the_user_prompt_hook_and_uninstall_removes_it() {
    isolated(&[], |home| {
        let settings = format!("{home}/.qoder/settings.json");
        // The registry half of uninstall owns only this binary's entries.
        let binary = installed_binary(home);
        let hook = build_qoder_hook_command(&binary, false).unwrap();
        write(
            &settings,
            &format!(
                "{{\"hooks\":{{\"UserPromptSubmit\":[{{\"hooks\":[{{\"type\":\
                 \"command\",\"command\":\"{}\"}}]}}]}}}}",
                hook.command
            ),
        );

        let pass = install(home, &binary, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        let upgraded = read(&settings);
        assert!(!upgraded.contains("UserPromptSubmit"), "{upgraded}");
        for expected in [
            "SessionStart",
            "SubagentStart",
            "PostToolUse",
            "\"matcher\": \"Read\"",
        ] {
            assert!(upgraded.contains(expected), "{expected}\n{upgraded}");
        }

        let pass = uninstall(home, &binary, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        let removed = read(&settings);
        assert!(
            !removed.contains("--dialect qoder"),
            "{removed}\n{}",
            pass.out
        );
    });
}

// C: cli_qwen_windows_hook_command_uses_powershell_schema
// The C passes `windows = true` to the editor; the pass takes the platform
// it runs on, so only a Windows build reaches the PowerShell schema.
#[test]
fn qwen_pass_writes_lifecycle_hooks_in_the_platform_schema() {
    isolated(&[], |home| {
        let settings = format!("{home}/.qwen/settings.json");
        let binary = if cfg!(windows) {
            "C:\\Program Files\\codebase-memory-mcp.exe"
        } else {
            BINARY
        };
        std::fs::create_dir_all(format!("{home}/.qwen")).unwrap();

        let pass = install(home, binary, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        let data = read(&settings);
        assert_eq!(data.contains("\"shell\": \"powershell\""), cfg!(windows));
        assert!(!data.contains("\"command_windows\""));
        for expected in [
            "SessionStart",
            "SubagentStart",
            "PostToolUse",
            "ReadFile",
            "hook-augment --dialect qwen",
        ] {
            assert!(data.contains(expected), "{expected}\n{data}");
        }
    });
}

// C: cli_copilot_install_upgrades_previous_manifest
#[test]
fn copilot_pass_upgrades_the_previous_manifest_and_uninstall_removes_it() {
    isolated(&[], |home| {
        let manifest = format!("{home}/.copilot/hooks/codebase-memory-mcp.json");
        let binary = installed_binary(home);
        let previous = build_copilot_hook_manifest(&binary, false).unwrap();
        let current = build_copilot_hook_manifest(&binary, true).unwrap();
        write(&format!("{home}/.copilot/mcp-config.json"), "{}\n");
        write(&manifest, &previous);

        for _ in 0..2 {
            let pass = install(home, &binary, false, false);
            assert!(pass.ok, "{}{}", pass.out, pass.err);
            assert_eq!(read(&manifest), current);
        }

        write(&manifest, &previous);
        let pass = uninstall(home, &binary, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert!(!Path::new(&manifest).exists());
    });
}

/// `test_count_exec_hook`: exec-form hooks under one event and matcher.
#[cfg(windows)]
fn count_exec_hook(
    root: &serde_json::Value,
    event: &str,
    matcher: &str,
    command: &str,
) -> usize {
    let entries = root["hooks"][event].as_array();
    entries
        .into_iter()
        .flatten()
        .filter(|entry| entry["matcher"].as_str() == Some(matcher))
        .flat_map(|entry| entry["hooks"].as_array().into_iter().flatten())
        .filter(|hook| {
            hook["type"].as_str() == Some("command")
                && hook["command"].as_str() == Some(command)
                && hook["args"] == serde_json::json!(["hook-augment"])
                && hook.get("shell").is_none()
                && hook.get("command_windows").is_none()
        })
        .count()
}

/// `test_count_hook_command`: hooks under one event with this command.
#[cfg(windows)]
fn count_hook_command(
    root: &serde_json::Value,
    event: &str,
    command: &str,
) -> usize {
    let entries = root["hooks"][event].as_array();
    entries
        .into_iter()
        .flatten()
        .flat_map(|entry| entry["hooks"].as_array().into_iter().flatten())
        .filter(|hook| hook["command"].as_str() == Some(command))
        .count()
}

// C: cli_windows_claude_lifecycle_migrates_only_exact_owned_legacy_state
#[cfg(windows)]
#[test]
fn windows_claude_lifecycle_migrates_only_exact_owned_legacy_state() {
    use crate::hooks::build_claude_hook_command;
    use serde_json::json;

    const FOREIGN_SCRIPT: &str = "@echo off\r\necho user-owned-hook\r\n";
    const FOREIGN_COMMAND: &str = "cmd.exe /d /s /c user-owned-hook.cmd";
    const SCRIPTS: [&str; 3] = [
        "cbm-code-discovery-gate",
        "cbm-session-reminder",
        "cbm-subagent-reminder",
    ];
    let envs = [
        ("CLAUDE_CONFIG_DIR", "{home}/.claude"),
        ("APPDATA", "{home}/AppData/Roaming"),
    ];
    isolated(&envs, |home| {
        let config_dir = format!("{home}/.claude");
        let hooks_dir = format!("{config_dir}/hooks");
        let settings = format!("{config_dir}/settings.json");
        // The install command normalizes the binary path before any
        // registration, so the owned exec command is spelled with '/'.
        let binary = format!("{home}/.local/bin/codebase-memory-mcp.exe")
            .replace('\\', "/");
        for name in SCRIPTS {
            write(&format!("{hooks_dir}/{name}"), FOREIGN_SCRIPT);
        }

        // Current `.cmd` wrapper, previous shell-quoted, released unquoted.
        let owned = |name: &str| {
            let dir = Some(config_dir.as_str());
            [
                build_claude_hook_command(&format!("{name}.cmd"), dir, true)
                    .unwrap(),
                build_claude_hook_command(name, dir, false).unwrap(),
                format!("{hooks_dir}/{name}"),
            ]
        };
        let session = owned("cbm-session-reminder");
        let subagent = owned("cbm-subagent-reminder");
        let entries = |matcher: &str, commands: &[String]| {
            let entry = |command: &str| {
                json!({
                    "matcher": matcher,
                    "hooks": [{"type": "command", "command": command}],
                })
            };
            let mut entries: Vec<_> =
                commands.iter().map(|command| entry(command)).collect();
            entries.push(entry(FOREIGN_COMMAND));
            entries
        };
        let initial = json!({"hooks": {
            "SessionStart": entries("startup", &session),
            "SubagentStart": entries("*", &subagent),
        }});
        write(&settings, &serde_json::to_string_pretty(&initial).unwrap());

        // Every owned spelling converges on one exec-form registration per
        // matcher, and foreign hooks are untouched.
        let check = |exec_expected: usize| {
            let root: serde_json::Value =
                serde_json::from_str(&read(&settings)).unwrap();
            let exec = count_exec_hook(&root, "SubagentStart", "*", &binary)
                + ["startup", "resume", "clear", "compact"]
                    .iter()
                    .map(|matcher| {
                        count_exec_hook(&root, "SessionStart", matcher, &binary)
                    })
                    .sum::<usize>();
            assert_eq!(exec, exec_expected, "{root:#}");
            for (event, commands) in
                [("SessionStart", &session), ("SubagentStart", &subagent)]
            {
                for command in commands {
                    assert_eq!(
                        count_hook_command(&root, event, command),
                        0,
                        "{command}\n{root:#}"
                    );
                }
                assert_eq!(
                    count_hook_command(&root, event, FOREIGN_COMMAND),
                    1,
                    "{root:#}"
                );
            }
        };

        let pass = install(home, &binary, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        check(5);
        for name in SCRIPTS {
            assert_eq!(read(&format!("{hooks_dir}/{name}")), FOREIGN_SCRIPT);
        }

        let pass = uninstall(home, &binary, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        check(0);
    });
}
