//! The install and uninstall passes over several clients at once, and the
//! `mori install` command, converted from the C suite.

use crate::install::commands::{self, System};
use crate::install::engine::sandbox::{
    Pass, install, isolated, plan_json, read, uninstall, write,
};
use crate::install::ffi::SELF_PATH_OVERRIDE;
use serde_json::Value;
use std::path::Path;

const BINARY: &str = "/usr/local/bin/codebase-memory-mcp";
const OPT_BINARY: &str = "/opt/codebase-memory-mcp";

/// Variables the C tests set on Windows only.
#[cfg(windows)]
const APPDATA: &[(&str, &str)] = &[("APPDATA", "{home}/AppData/Roaming")];
#[cfg(not(windows))]
const APPDATA: &[(&str, &str)] = &[];

const GOOSE_DIR: &str = if cfg!(windows) {
    "AppData/Roaming/Block/goose/config"
} else {
    ".config/goose"
};
const ZED_DIR: &str = if cfg!(target_os = "macos") {
    "Library/Application Support/Zed"
} else if cfg!(windows) {
    "AppData/Roaming/Zed"
} else {
    ".config/zed"
};
const ZED_AGENTS: &str = if cfg!(windows) {
    "AppData/Roaming/Zed/AGENTS.md"
} else {
    ".config/zed/AGENTS.md"
};
const HOOK_SCRIPTS: [&str; 3] = if cfg!(windows) {
    [
        "cbm-code-discovery-gate.cmd",
        "cbm-session-reminder.cmd",
        "cbm-subagent-reminder.cmd",
    ]
} else {
    [
        "cbm-code-discovery-gate",
        "cbm-session-reminder",
        "cbm-subagent-reminder",
    ]
};

/// `test_released_session_hook_script`.
const RELEASED_SESSION_SCRIPT: &str = concat!(
    "#!/usr/bin/env bash\n",
    "# SessionStart hook: remind agent to use codebase-memory-mcp tools.\n",
    "# Installed by codebase-memory-mcp. ",
    "Fires on startup/resume/clear/compact.\n",
    "cat << 'REMINDER'\n",
    "CRITICAL - Code Discovery Protocol:\n",
    "1. ALWAYS use codebase-memory-mcp tools FIRST for ANY code exploration:\n",
    "   - search_graph(name_pattern/label/qn_pattern) ",
    "to find functions/classes/routes\n",
    "   - trace_path(function_name, mode=calls|data_flow|cross_service) ",
    "for call chains\n",
    "   - get_code_snippet(qualified_name) ",
    "for exact symbol source (precise ranges)\n",
    "   - query_graph(query) for complex Cypher patterns\n",
    "   - get_architecture(aspects) for project structure\n",
    "   - search_code(pattern) for text search (graph-augmented grep)\n",
    "2. Use Grep/Glob/Read freely for text, configs, non-code files, and\n",
    "   always Read a file before editing it.\n",
    "3. If a project is not indexed yet, run index_repository FIRST.\n",
    "REMINDER\n",
);

/// `test_released_subagent_hook_script`.
const RELEASED_SUBAGENT_SCRIPT: &str = concat!(
    "#!/usr/bin/env bash\n",
    "# SubagentStart hook: tell subagents to use codebase-memory-mcp tools.\n",
    "# Installed by codebase-memory-mcp. Fires when any subagent is spawned.\n",
    "# SubagentStart injects context via JSON additionalContext, ",
    "not plain stdout.\n",
    "cat << 'REMINDER'\n",
    "{\"hookSpecificOutput\":{\"hookEventName\":\"SubagentStart\",",
    "\"additionalContext\":\"Code discovery: prefer codebase-memory-mcp tools ",
    "(search_graph, trace_path, get_code_snippet, query_graph, ",
    "get_architecture, ",
    "search_code) over grep/file-read for navigating code. ",
    "Use Grep/Glob/Read for ",
    "text, configs, and non-code files.\"}}\n",
    "REMINDER\n",
);

/// `test_build_released_gate_hook_script`.
fn released_gate_script(binary: &str) -> String {
    format!(
        concat!(
            "#!/usr/bin/env bash\n",
            "# codebase-memory-mcp search augmenter (Claude Code PreToolUse).\n",
            "# NOTE: the legacy filename is kept for zero-migration upgrades.\n",
            "# Despite the name this NEVER blocks a tool call - it only adds\n",
            "# graph context. Any failure is silent (exit 0, no output).\n",
            "BIN=\"{}\"\n",
            "[ -x \"$BIN\" ] || exit 0\n",
            "\"$BIN\" hook-augment 2>/dev/null\n",
            "exit 0\n",
        ),
        binary
    )
}

fn mkdirs(home: &str, dirs: &[&str]) {
    for dir in dirs {
        std::fs::create_dir_all(format!("{home}/{dir}")).unwrap();
    }
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

/// Puts a fake agent program on the sandbox PATH.
fn program(home: &str, name: &str) {
    let suffix = if cfg!(windows) { ".exe" } else { "" };
    let path = format!("{home}/bin/{name}{suffix}");
    write(&path, "#!/bin/sh\nexit 0\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(&path, mode).unwrap();
    }
}

/// The binary path `mori uninstall` passes to the uninstall pass.
fn legacy_binary(home: &str) -> String {
    let suffix = if cfg!(windows) { ".exe" } else { "" };
    format!("{home}/.local/bin/codebase-memory-mcp{suffix}")
}

/// The agent half of `mori uninstall --yes`.
fn uninstall_all(home: &str) -> Pass {
    uninstall(home, &legacy_binary(home), false)
}

#[track_caller]
fn assert_has(path: &str, terms: &[&str]) {
    let text = read(path);
    for term in terms {
        assert!(text.contains(term), "{path} lacks {term:?}:\n{text}");
    }
}

#[track_caller]
fn assert_lacks(path: &str, terms: &[&str]) {
    let text = read(path);
    assert!(!text.is_empty(), "{path} is missing or empty");
    for term in terms {
        assert!(!text.contains(term), "{path} has {term:?}:\n{text}");
    }
}

fn parsed(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

/// `test_json_string_array_contains`.
fn lists(root: &Value, key: &str, expected: &str) -> bool {
    root[key]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item == expected))
}

/// `test_count_exec_hook`: hooks under `event` with this matcher that run
/// `command` with the one argument `arg`.
fn exec_hooks(
    root: &Value,
    event: &str,
    matcher: &str,
    command: &str,
    arg: &str,
) -> usize {
    let Some(entries) = root["hooks"][event].as_array() else {
        return 0;
    };
    entries
        .iter()
        .filter(|entry| entry["matcher"] == matcher)
        .flat_map(|entry| entry["hooks"].as_array().into_iter().flatten())
        .filter(|hook| {
            hook["type"] == "command"
                && hook["command"] == command
                && hook["args"] == serde_json::json!([arg])
                && hook.get("shell").is_none()
                && hook.get("command_windows").is_none()
        })
        .count()
}

/// `cbm_cmd_install` with the C tests' self-path override.
fn install_command(binary: &str, args: &[&[u8]]) -> i32 {
    *SELF_PATH_OVERRIDE.lock().unwrap() = Some(binary.to_owned());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    commands::install(args, &mut System, &mut out, &mut err).unwrap()
}

// C: cli_activation_guard_is_bypassed_for_dry_run_and_plan
// The C counted reservations on a fake guard. Rust has no such seam: the
// sandbox has no daemon, so a dry run that reached the guard would fail.
#[test]
fn dry_run_commands_finish_without_the_activation_guard() {
    isolated(&[("CBM_CACHE_DIR", "{home}/cache")], |_home| {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let installed = commands::install(
            &[b"--dry-run", b"--yes"],
            &mut System,
            &mut out,
            &mut err,
        );
        assert_eq!(installed.unwrap(), 0);
        // update only prints upgrade steps, and always exits non-zero.
        assert_eq!(commands::update(&mut err).unwrap(), 1);
        let uninstalled = crate::install::uninstall::uninstall(
            &[b"--dry-run", b"--yes"],
            &mut std::io::empty(),
            &mut out,
            &mut err,
        );
        assert_eq!(uninstalled, 0, "{}", String::from_utf8_lossy(&err));
    });
}

// C: cli_install_registers_mori_graph_without_skills
#[test]
fn install_command_registers_mori_graph_and_writes_no_extras() {
    isolated(&[], |home| {
        write(&format!("{home}/.claude/settings.json"), "{}\n");
        mkdirs(home, &[".codex"]);
        let claude_json = format!("{home}/.claude.json");
        let codex_toml = format!("{home}/.codex/config.toml");

        assert_eq!(install_command("/opt/mori/bin/mori", &[]), 0);
        let (claude, codex) = (read(&claude_json), read(&codex_toml));
        assert!(claude.contains("\"mori-graph\""), "{claude}");
        assert!(claude.contains("\"/opt/mori/bin/mori\""), "{claude}");
        assert!(!claude.contains("codebase-memory-mcp"), "{claude}");
        assert!(codex.contains("[mcp_servers.mori-graph]"), "{codex}");
        assert!(
            codex.contains("command = \"/opt/mori/bin/mori\""),
            "{codex}"
        );
        assert!(codex.contains("CBM_CACHE_DIR"), "{codex}");
        assert!(!codex.contains("codebase-memory-mcp"), "{codex}");

        assert_eq!(install_command("/opt/mori/bin/mori", &[b"--yes"]), 0);
        assert_eq!(read(&claude_json), claude);
        assert_eq!(read(&codex_toml), codex);

        // An entry that names another binary is the user's to edit.
        assert_eq!(install_command("/opt/mori/next/bin/mori", &[]), 1);
        assert_eq!(read(&claude_json), claude);

        for extra in ["skills", "agents", "hooks"] {
            assert!(!exists(&format!("{home}/.claude/{extra}")), "{extra}");
        }
    });
}

// C: cli_install_dry_run_writes_nothing
#[test]
fn install_command_dry_run_writes_nothing() {
    isolated(&[], |home| {
        mkdirs(home, &[".codex"]);
        assert_eq!(install_command("/opt/mori/bin/mori", &[b"--dry-run"]), 0);
        assert!(!exists(&format!("{home}/.codex/config.toml")));
        assert!(!exists(&format!("{home}/.claude.json")));
    });
}

// C: cli_install_follows_user_owned_client_config_links
#[cfg(unix)]
#[test]
fn install_command_writes_through_config_symlinks() {
    isolated(&[], |home| {
        let claude_link = format!("{home}/.claude.json");
        let codex_link = format!("{home}/.codex/config.toml");
        let claude_target = format!("{home}/claude.json");
        let codex_target = format!("{home}/codex.toml");
        mkdirs(home, &[".codex"]);
        write(&claude_target, "{\"theme\":\"dark\"}\n");
        write(&codex_target, "model = \"keep\"\n");
        std::os::unix::fs::symlink(&claude_target, &claude_link).unwrap();
        std::os::unix::fs::symlink(&codex_target, &codex_link).unwrap();

        assert_eq!(install_command("/opt/mori/bin/mori", &[]), 0);

        for link in [&claude_link, &codex_link] {
            let state = std::fs::symlink_metadata(link).unwrap();
            assert!(state.file_type().is_symlink(), "{link}");
        }
        assert_has(
            &claude_target,
            &[
                "\"theme\":\"dark\"",
                "\"mori-graph\"",
                "\"/opt/mori/bin/mori\"",
            ],
        );
        assert_has(
            &codex_target,
            &[
                "model = \"keep\"",
                "[mcp_servers.mori-graph]",
                "command = \"/opt/mori/bin/mori\"",
            ],
        );
    });
}

// C: cli_install_plan_receipt_no_mutation_issue388
#[test]
fn plan_receipt_names_targets_and_creates_no_config() {
    isolated(&[], |home| {
        mkdirs(home, &[".cursor", ".codex"]);
        let plan = plan_json(home, BINARY).expect("a receipt");
        for required in [
            "agent.install.plan.v1",
            "writes_started",
            "next_safe_command",
            "cursor",
            ".cursor/mcp.json",
            ".codex/config.toml",
        ] {
            assert!(plan.contains(required), "no {required} in {plan}");
        }
        assert!(!exists(&format!("{home}/.cursor/mcp.json")));
        assert!(!exists(&format!("{home}/.codex/config.toml")));
    });
}

/// The clients the two "new agent" C tests detect.
fn new_agent_home(home: &str) {
    mkdirs(
        home,
        &[
            ".hermes",
            ".openhands",
            ".cline",
            ".qwen",
            ".copilot",
            ".factory",
            ".config/crush",
            GOOSE_DIR,
            ".vibe",
            ".grok",
            ".agentty",
        ],
    );
    write(&format!("{home}/.copilot/mcp-config.json"), "{}\n");
}

// C: cli_new_agent_install_plans_use_documented_paths
#[test]
fn plan_uses_the_documented_paths_of_the_newer_clients() {
    isolated(APPDATA, |home| {
        new_agent_home(home);
        let plan = plan_json(home, BINARY).expect("a receipt");
        let goose_config = format!("/{GOOSE_DIR}/config.yaml");
        let mut expected = vec![
            "\"hermes\"",
            "/.hermes/config.yaml",
            "/.hermes/skills/codebase-memory/SKILL.md",
            "\"openhands\"",
            "/.openhands/mcp.json",
            "/.openhands/settings.json",
            "/.agents/skills/codebase-memory/SKILL.md",
            "\"cline\"",
            "/.cline/mcp.json",
            "/.cline/data/settings/cline_mcp_settings.json",
            "\"qwen\"",
            "/.qwen/settings.json",
            "\"copilot-cli\"",
            "/.copilot/mcp-config.json",
            "/.copilot/hooks/codebase-memory-mcp.json",
            "\"factory-droid\"",
            "/.factory/mcp.json",
            "/.factory/AGENTS.md",
            "\"crush\"",
            "/.config/crush/crush.json",
            "/.config/crush/codebase-memory.md",
            "\"goose\"",
            &goose_config,
            "/.config/goose/.goosehints",
            "\"mistral-vibe\"",
            "/.vibe/config.toml",
            "/.vibe/AGENTS.md",
            "\"grok\"",
            "/.grok/config.toml",
            "/.grok/rules/codebase-memory.md",
            "/.grok/skills/codebase-memory/SKILL.md",
            "/.grok/agents/codebase-memory.md",
            "\"agentty\"",
            "/.agentty/mcp.json",
            "/.agentty/skills/codebase-memory/SKILL.md",
        ];
        if !cfg!(windows) {
            expected.push("/.factory/hooks.json");
        }
        for path in expected {
            assert!(plan.contains(path), "no {path} in {plan}");
        }
    });
}

// C: cli_new_agent_configs_use_documented_schemas
#[test]
fn install_writes_the_documented_schema_of_each_newer_client() {
    isolated(APPDATA, |home| {
        new_agent_home(home);
        install(home, BINARY, false, false);
        let at = |relative: &str| format!("{home}/{relative}");

        assert_has(
            &at(".hermes/config.yaml"),
            &["mcp_servers:", "codebase-memory-mcp:", "command:", BINARY],
        );
        assert_has(
            &at(".hermes/skills/codebase-memory/SKILL.md"),
            &[
                "name: codebase-memory",
                "search_graph",
                "delegate_task",
                "context",
            ],
        );

        let standard_json = ["mcpServers", "codebase-memory-mcp", BINARY];
        let shared_skill =
            ["name: codebase-memory", "search_graph", "trace_path"];
        assert_has(&at(".openhands/mcp.json"), &standard_json);
        assert_has(
            &at(".agents/skills/codebase-memory/SKILL.md"),
            &shared_skill,
        );
        assert_has(&at(".cline/mcp.json"), &standard_json);
        assert_has(
            &at(".cline/data/settings/cline_mcp_settings.json"),
            &standard_json,
        );
        assert_has(&at(".qwen/settings.json"), &standard_json);
        assert_has(
            &at(".qwen/settings.json"),
            &[
                "SessionStart",
                "SubagentStart",
                "PostToolUse",
                "ReadFile",
                "hook-augment",
                "--dialect qwen",
                "\"timeout\": 5000",
            ],
        );

        assert_has(
            &at(".copilot/mcp-config.json"),
            &[
                "mcpServers",
                "codebase-memory-mcp",
                "\"type\"",
                "local",
                BINARY,
            ],
        );
        assert_has(
            &at(".copilot/hooks/codebase-memory-mcp.json"),
            &[
                "\"version\"",
                "sessionStart",
                "subagentStart",
                "hook-augment",
                "--dialect",
                "copilot",
                "\"bash\"",
                "\"powershell\"",
                "\"timeoutSec\"",
            ],
        );

        assert_has(
            &at(".factory/mcp.json"),
            &["mcpServers", "codebase-memory-mcp", "stdio", BINARY],
        );
        assert_has(&at(".factory/AGENTS.md"), &shared_skill[1..]);
        let factory_hooks = at(".factory/hooks.json");
        if cfg!(windows) {
            assert!(!exists(&factory_hooks));
        } else {
            assert_has(
                &factory_hooks,
                &[
                    "SessionStart",
                    "PostToolUse",
                    "Read",
                    "hook-augment",
                    "--dialect factory",
                    "timeout",
                ],
            );
            let hooks = read(&factory_hooks);
            assert_eq!(hooks.matches("\"matcher\"").count(), 1, "{hooks}");
        }

        assert_has(
            &at(".config/crush/crush.json"),
            &[
                "\"mcp\"",
                "codebase-memory-mcp",
                "stdio",
                BINARY,
                "\"options\"",
                "context_paths",
                "codebase-memory.md",
            ],
        );
        assert_has(
            &at(".config/crush/codebase-memory.md"),
            &["search_graph", "task", "MCP", "grep"],
        );
        assert!(!exists(&at(".config/crush/CRUSH.md")));

        assert_has(
            &at(&format!("{GOOSE_DIR}/config.yaml")),
            &[
                "extensions:",
                "codebase-memory-mcp:",
                "type:",
                "stdio",
                "cmd:",
                BINARY,
            ],
        );
        let durable_hint = ["search_graph", "trace_path", "grep"];
        assert_has(&at(".config/goose/.goosehints"), &durable_hint);

        assert_has(
            &at(".vibe/config.toml"),
            &[
                "[[mcp_servers]]",
                "name = \"codebase-memory-mcp\"",
                "transport = \"stdio\"",
                "args = []",
                BINARY,
            ],
        );
        assert_has(&at(".vibe/AGENTS.md"), &durable_hint);
        assert_has(
            &at(".grok/config.toml"),
            &[
                "[mcp_servers.codebase-memory-mcp]",
                "command = \"",
                "args = []",
                BINARY,
            ],
        );
        assert_has(&at(".grok/rules/codebase-memory.md"), &durable_hint);

        // agentty takes the standard mcpServers shape and the shared skill.
        assert_has(&at(".agentty/mcp.json"), &standard_json);
        assert_has(
            &at(".agentty/skills/codebase-memory/SKILL.md"),
            &shared_skill,
        );
    });
}

// C: cli_agent_reinstall_preserves_foreign_policy_entries
#[test]
fn install_refuses_foreign_entries_under_its_server_name() {
    isolated(&[], |home| {
        let files = [
            (
                ".cline/mcp.json",
                concat!(
                    "{\"mcpServers\":{\"codebase-memory-mcp\":{",
                    "\"command\":\"/opt/user-tool\",",
                    "\"args\":[],\"disabled\":true,\"autoApprove\":[\"read\"],",
                    "\"userField\":\"cline\"}}}\n",
                ),
            ),
            (
                ".copilot/mcp-config.json",
                concat!(
                    "{\"mcpServers\":{\"codebase-memory-mcp\":{",
                    "\"type\":\"local\",",
                    "\"command\":\"/opt/user-tool\",\"args\":[],",
                    "\"tools\":[\"search_graph\"],",
                    "\"env\":{\"KEEP\":\"1\"},",
                    "\"userField\":\"copilot\"}}}\n",
                ),
            ),
            (
                ".factory/mcp.json",
                concat!(
                    "{\"mcpServers\":{\"codebase-memory-mcp\":{",
                    "\"command\":\"/opt/user-tool\",",
                    "\"args\":[],\"disabled\":true,",
                    "\"userField\":\"factory\"}}}\n",
                ),
            ),
            (
                ".config/opencode/opencode.json",
                concat!(
                    "{\"mcp\":{\"codebase-memory-mcp\":{\"type\":\"local\",",
                    "\"command\":[\"/opt/user-tool\"],\"enabled\":false,",
                    "\"userField\":\"opencode\"}}}\n",
                ),
            ),
        ];
        let openclaw = format!("{home}/.openclaw/openclaw.json");
        for (file, original) in files {
            write(&format!("{home}/{file}"), original);
        }
        write(
            &openclaw,
            concat!(
                "{\"mcp\":{\"servers\":{\"codebase-memory-mcp\":{",
                "\"command\":\"/opt/user-tool\",\"args\":[],\"enabled\":false,",
                "\"userField\":\"openclaw\"}}}}\n",
            ),
        );

        let pass = install(home, "/new/codebase-memory-mcp", false, false);
        assert!(!pass.ok, "{}{}", pass.out, pass.err);
        for (file, original) in files {
            assert_eq!(read(&format!("{home}/{file}")), original, "{file}");
        }
        // OpenClaw keeps the entry and still gains the compaction section.
        assert_has(
            &openclaw,
            &[
                "/opt/user-tool",
                "\"enabled\":false",
                "\"userField\":\"openclaw\"",
                "Codebase Knowledge Graph (codebase-memory-mcp)",
            ],
        );
    });
}

// C: cli_existing_agents_install_durable_child_context
#[test]
fn older_clients_get_durable_context_for_sessions_and_children() {
    isolated(&[], |home| {
        mkdirs(
            home,
            &[".openclaw", ".kiro/settings", ".config/opencode", ZED_DIR],
        );
        let plan = plan_json(home, BINARY).expect("a receipt");
        for path in [
            ".openclaw/workspace/AGENTS.md",
            ".openclaw/workspace/TOOLS.md",
            ".kiro/steering/codebase-memory.md",
            ".config/opencode/AGENTS.md",
            ZED_AGENTS,
        ] {
            assert!(plan.contains(&format!("/{path}")), "no {path} in {plan}");
        }

        install(home, BINARY, false, false);
        let durable = ["Codebase Memory", "search_graph", "trace_path", "grep"];
        let at = |relative: &str| format!("{home}/{relative}");
        assert_has(&at(".openclaw/workspace/AGENTS.md"), &durable);
        assert_has(&at(".openclaw/workspace/TOOLS.md"), &durable);
        assert_has(
            &at(".openclaw/openclaw.json"),
            &[
                "postCompactionSections",
                "Codebase Knowledge Graph (codebase-memory-mcp)",
            ],
        );
        assert_has(&at(".kiro/steering/codebase-memory.md"), &durable);
        assert_has(&at(".config/opencode/AGENTS.md"), &durable);
        assert_has(&at(ZED_AGENTS), &durable);
    });
}

// C: cli_durable_profiles_follow_current_vendor_paths
#[test]
fn durable_profiles_follow_vendor_directories_and_safe_schemas() {
    let envs = [
        ("CODEX_HOME", "{home}/vendor-codex"),
        ("QWEN_HOME", "{home}/vendor-qwen"),
        ("COPILOT_HOME", "{home}/vendor-copilot"),
        ("CLINE_DATA_DIR", "{home}/vendor-cline-data"),
        ("KIRO_HOME", "{home}/vendor-kiro"),
        ("VIBE_HOME", "{home}/vendor-vibe"),
        ("GROK_HOME", "{home}/vendor-grok"),
    ];
    isolated(&envs, |home| {
        mkdirs(
            home,
            &[
                "vendor-codex",
                "vendor-qwen",
                "vendor-copilot",
                "vendor-cline-data",
                "vendor-kiro",
                "vendor-vibe",
                "vendor-grok",
                ".claude",
                ".cursor",
                ".config/opencode",
                ".factory",
                ".cline",
                ".config/kilo",
                ZED_DIR,
            ],
        );
        let at = |relative: &str| format!("{home}/{relative}");
        write(&at(".claude.json"), "{}\n");
        write(&at("vendor-copilot/mcp-config.json"), "{}\n");
        let qwen_settings = at("vendor-qwen/settings.json");
        write(&qwen_settings, "{\"disableAllHooks\":true}\n");

        let plan = plan_json(home, OPT_BINARY).expect("a receipt");
        for expected in [
            "\"skill_files_planned\"",
            "\"agent_files_planned\"",
            "\"prompt_files_planned\"",
            "\"instruction_files_planned\"",
            "/.claude/agents/codebase-memory.md",
            "/vendor-codex/agents/codebase-memory.toml",
            "/.cursor/skills/codebase-memory/SKILL.md",
            "/.cursor/agents/codebase-memory.md",
            "/.config/opencode/skills/codebase-memory/SKILL.md",
            "/.config/opencode/agents/codebase-memory.md",
            "/vendor-qwen/skills/codebase-memory/SKILL.md",
            "/vendor-qwen/agents/codebase-memory.md",
            "/vendor-copilot/skills/codebase-memory/SKILL.md",
            "/vendor-copilot/agents/codebase-memory.agent.md",
            "/.cline/mcp.json",
            "/vendor-cline-data/settings/cline_mcp_settings.json",
            "/.cline/rules/codebase-memory-mcp.md",
            "/.cline/skills/codebase-memory/SKILL.md",
            "/vendor-kiro/skills/codebase-memory/SKILL.md",
            "/vendor-kiro/agents/codebase-memory.json",
            "/vendor-vibe/skills/codebase-memory/SKILL.md",
            "/vendor-vibe/agents/codebase-memory.toml",
            "/vendor-vibe/prompts/codebase-memory.md",
            "/vendor-grok/skills/codebase-memory/SKILL.md",
            "/vendor-grok/agents/codebase-memory.md",
            "/vendor-grok/agents/codebase-memory-scout.md",
            "/vendor-grok/agents/codebase-memory-auditor.md",
            "/.config/kilo/agents/codebase-memory.md",
            "/.factory/skills/codebase-memory/SKILL.md",
            "/.factory/droids/codebase-memory.md",
            "/.agents/skills/codebase-memory/SKILL.md",
        ] {
            assert!(plan.contains(expected), "no {expected} in {plan}");
        }
        for risky in [
            "approvedTools",
            "autoApprove",
            "enable_instructions",
            "yolo",
            "experimental",
        ] {
            assert!(!plan.contains(risky), "{risky} in {plan}");
        }

        let pass = install(home, OPT_BINARY, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        let graph_terms = ["codebase-memory", "search_graph", "trace_path"];

        assert_has(
            &at(".claude/agents/codebase-memory.md"),
            &[
                "name: codebase-memory",
                "mcpServers: [mori-graph]",
                "mcp__mori-graph__search_graph",
                "mcp__mori-graph__check_index_coverage",
                "permissionMode: plan",
                "skills: [mori-graph]",
                "search_graph",
            ],
        );

        let codex_agent = at("vendor-codex/agents/codebase-memory.toml");
        assert_has(
            &codex_agent,
            &[
                "name = \"codebase-memory\"",
                "description = ",
                "developer_instructions = ",
                "sandbox_mode = \"read-only\"",
                "[mcp_servers.mori-graph]",
                "command = \"/opt/codebase-memory-mcp\"",
                "args = [\"--tool-profile=analysis\"]",
                "check_index_coverage",
            ],
        );
        assert_lacks(
            &codex_agent,
            &[
                "model =",
                "index_repository",
                "delete_project",
                "manage_adr",
                "ingest_traces",
            ],
        );

        let cursor_agent = at(".cursor/agents/codebase-memory.md");
        assert_has(
            &cursor_agent,
            &[
                "name: codebase-memory",
                "model: inherit",
                "readonly: true",
                "parent agent",
                "search_graph",
            ],
        );
        assert_lacks(
            &cursor_agent,
            &["Use codebase-memory-mcp for read-only structural discovery"],
        );

        assert_has(
            &at(".config/opencode/agents/codebase-memory.md"),
            &[
                "description:",
                "mode: subagent",
                "\"*\": deny",
                "read: allow",
                "mori-graph_search_graph\": allow",
                "check_index_coverage",
            ],
        );

        let qwen_agent = at("vendor-qwen/agents/codebase-memory.md");
        assert_has(
            &qwen_agent,
            &[
                "name: codebase-memory",
                "model: inherit",
                "approvalMode: plan",
                "tools:",
                "read_file",
                "mcp__mori-graph__search_graph",
                "mcp__mori-graph__check_index_coverage",
                "search_graph",
            ],
        );
        assert_lacks(
            &qwen_agent,
            &["permissionMode:", "mcp__codebase-memory__"],
        );
        assert_has(
            &qwen_settings,
            &["\"disableAllHooks\":true", "SessionStart", "SubagentStart"],
        );

        let copilot_agent = at("vendor-copilot/agents/codebase-memory.agent.md");
        assert_has(
            &copilot_agent,
            &[
                "name: codebase-memory",
                "description:",
                "search_graph",
                "mori-graph/check_index_coverage",
            ],
        );
        assert_lacks(&copilot_agent, &["mcp-servers:", "permissions:"]);

        let kiro_agent = at("vendor-kiro/agents/codebase-memory.json");
        assert_has(
            &kiro_agent,
            &[
                "\"name\": \"codebase-memory\"",
                "\"tools\"",
                "\"read\"",
                "\"@mori-graph/search_graph\"",
                "\"includeMcpJson\": false",
                "\"mcpServers\"",
                "/opt/codebase-memory-mcp",
                "check_index_coverage",
                "--tool-profile",
                "analysis",
                "search_graph",
            ],
        );
        let kiro = parsed(&read(&kiro_agent));
        assert!(kiro.is_object(), "{kiro}");
        assert_eq!(kiro["tools"].as_array().map(Vec::len), Some(14));
        assert_eq!(kiro["tools"][0], "read");
        assert_eq!(kiro["tools"][3], "@mori-graph/search_graph");
        assert_eq!(kiro["includeMcpJson"], false);
        let kiro_server = &kiro["mcpServers"]["mori-graph"];
        assert_eq!(kiro_server["command"], "/opt/codebase-memory-mcp");
        assert_eq!(
            kiro_server["args"],
            serde_json::json!(["--tool-profile", "analysis"])
        );
        assert!(kiro.get("allowedTools").is_none());

        for skill in [
            ".cursor/skills/codebase-memory/SKILL.md",
            ".config/opencode/skills/codebase-memory/SKILL.md",
            ".factory/skills/codebase-memory/SKILL.md",
            ".agents/skills/codebase-memory/SKILL.md",
            "vendor-qwen/skills/codebase-memory/SKILL.md",
            "vendor-copilot/skills/codebase-memory/SKILL.md",
            ".cline/skills/codebase-memory/SKILL.md",
            "vendor-kiro/skills/codebase-memory/SKILL.md",
            "vendor-vibe/skills/codebase-memory/SKILL.md",
            "vendor-grok/skills/codebase-memory/SKILL.md",
        ] {
            assert_has(&at(skill), &graph_terms);
        }
        assert_has(&at(".cline/mcp.json"), &graph_terms[..1]);
        assert_has(
            &at("vendor-cline-data/settings/cline_mcp_settings.json"),
            &graph_terms[..1],
        );

        let kilo_agent = at(".config/kilo/agents/codebase-memory.md");
        assert_has(
            &kilo_agent,
            &[
                "mode: subagent",
                "\"*\": deny",
                "\"mori-graph_search_graph\": allow",
                "\"mori-graph_get_code_snippet\": allow",
                "\"mori-graph_check_index_coverage\": allow",
                "Tier 2",
            ],
        );
        assert_lacks(
            &kilo_agent,
            &[
                "\n  bash:",
                "\n  edit:",
                "mori-graph_*",
                "delete_project",
                "manage_adr",
            ],
        );

        let vibe_agent = at("vendor-vibe/agents/codebase-memory.toml");
        assert_has(
            &vibe_agent,
            &[
                "agent_type = \"subagent\"",
                "safety = \"safe\"",
                "system_prompt_id = \"codebase-memory\"",
                "\"mori-graph_search_graph\"",
                "\"mori-graph_get_code_snippet\"",
                "\"mori-graph_check_index_coverage\"",
            ],
        );
        assert_lacks(
            &vibe_agent,
            &["mori-graph_*", "delete_project", "manage_adr"],
        );
        assert_has(
            &at("vendor-vibe/prompts/codebase-memory.md"),
            &["mori-graph", "search_graph", "trace_path"],
        );

        let grok_agent = at("vendor-grok/agents/codebase-memory.md");
        assert_has(
            &grok_agent,
            &[
                "name: codebase-memory\n",
                "tools: read_file, grep, list_dir, search_tool, use_tool",
                "mcpInheritance:\n  named:\n    - mori-graph",
                "mori-graph__search_graph",
                "mori-graph__check_index_coverage",
                "Tier 2",
            ],
        );
        assert_lacks(
            &grok_agent,
            &["mori-graph__*", "delete_project", "manage_adr"],
        );

        let factory_agent = at(".factory/droids/codebase-memory.md");
        assert_has(
            &factory_agent,
            &[
                "name: codebase-memory",
                "model: inherit",
                "tools: [\"Read\", \"LS\", \"Grep\", \"Glob\"",
                "mcp__mori-graph__search_graph",
                "search_graph",
                "check_index_coverage",
            ],
        );
        assert_lacks(&factory_agent, &["mcpServers"]);
    });
}

// C: cli_warp_installs_shared_skill_without_mcp_or_permissions
#[test]
fn warp_gets_only_the_shared_skill_and_user_edits_survive_uninstall() {
    isolated(&[], |home| {
        program(home, "oz");
        let skill_path =
            format!("{home}/.agents/skills/codebase-memory/SKILL.md");
        let warp_mcp = format!("{home}/.warp/mcp.json");

        let plan = plan_json(home, OPT_BINARY).expect("a receipt");
        let root = parsed(&plan);
        assert!(lists(&root, "agents_detected", "warp"), "{plan}");
        assert!(lists(&root, "skill_files_planned", &skill_path), "{plan}");
        for absent in [warp_mcp.as_str(), "autoApprove", "allowlist"] {
            assert!(!plan.contains(absent), "{absent} in {plan}");
        }

        let pass = install(home, OPT_BINARY, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert_has(
            &skill_path,
            &[
                "name: codebase-memory",
                "search_graph",
                "trace_path",
                "grep",
            ],
        );
        assert_lacks(&skill_path, &["autoApprove", "alwaysAllow", "permission"]);
        assert!(!exists(&warp_mcp));

        let modified =
            "---\nname: codebase-memory\n---\nUser-owned Warp skill.\n";
        write(&skill_path, modified);
        let pass = uninstall_all(home);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert_eq!(read(&skill_path), modified);
    });
}

// C: cli_owned_durable_profiles_preserve_user_files
#[test]
fn owned_profiles_refuse_foreign_files_and_keep_user_changes() {
    isolated(&[], |home| {
        mkdirs(
            home,
            &[
                ".codex",
                ".cursor/agents",
                ".config/opencode",
                ".qwen",
                ".copilot",
                ".kiro",
            ],
        );
        let at = |relative: &str| format!("{home}/{relative}");
        write(&at(".copilot/mcp-config.json"), "{}\n");
        let cursor_agent = at(".cursor/agents/codebase-memory.md");
        let foreign_cursor =
            "---\nname: codebase-memory\n---\nUser-owned Cursor agent.\n";
        write(&cursor_agent, foreign_cursor);

        let pass = install(home, OPT_BINARY, true, false);
        assert!(!pass.ok, "the foreign Cursor agent is an install error");
        assert_eq!(read(&cursor_agent), foreign_cursor);

        let codex_agent = at(".codex/agents/codebase-memory.toml");
        let copilot_skill = at(".copilot/skills/codebase-memory/SKILL.md");
        let opencode_agent = at(".config/opencode/agents/codebase-memory.md");
        for installed in [&codex_agent, &copilot_skill, &opencode_agent] {
            assert!(exists(installed), "{installed}\n{}{}", pass.out, pass.err);
        }
        let modified_codex = "name = \"user-owned-codebase-memory\"\n";
        let modified_skill =
            "---\nname: codebase-memory\ndescription: User copy.\n---\n";
        write(&codex_agent, modified_codex);
        write(&copilot_skill, modified_skill);

        let pass = uninstall_all(home);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert_eq!(read(&codex_agent), modified_codex);
        assert_eq!(read(&copilot_skill), modified_skill);
        assert_eq!(read(&cursor_agent), foreign_cursor);
        assert!(!exists(&opencode_agent));
    });
}

// C: cli_dry_run_predicts_refused_hook_script_issue1387
#[test]
fn dry_run_warns_about_a_hook_script_it_would_not_replace() {
    isolated(&[], |home| {
        write(&format!("{home}/.claude.json"), "{}\n");
        // A gate script that is not ours: a manual install of another binary.
        write(
            &format!("{home}/.claude/hooks/cbm-code-discovery-gate"),
            concat!(
                "#!/usr/bin/env bash\n",
                "# codebase-memory-mcp search augmenter ",
                "(Claude Code PreToolUse).\n",
                "BIN=\"/opt/tools/cbm/codebase-memory-mcp\"\n",
                "exec 0\n",
            ),
        );
        let pass = install(home, "/opt/other/codebase-memory-mcp", false, true);
        assert!(pass.out.contains("cbm-code-discovery-gate"), "{}", pass.out);
        assert!(
            ["not ours", "would be skipped", "refuse"]
                .iter()
                .any(|warning| pass.out.contains(warning)),
            "{}",
            pass.out
        );
    });
}

// C: cli_agent_client_registry_routes_plan_install_and_uninstall
// engine/registry_test.rs covers plan routing for other registry clients;
// this is the C fixture run through plan, install and uninstall.
#[test]
fn registry_clients_route_through_plan_install_and_uninstall() {
    let envs = [
        ("CBM_ROO_CONFIG_PATH", "{home}/explicit/roo.json"),
        ("CBM_CODY_CONFIG_PATH", "{home}/explicit/cody.json"),
    ];
    isolated(&envs, |home| {
        let at = |relative: &str| format!("{home}/{relative}");
        mkdirs(home, &[".pi/agent"]);
        program(home, "qodercli");
        program(home, "pi");
        let qoder_settings = at(".qoder/settings.json");
        let qoder_skill = at(".qoder/skills/codebase-memory/SKILL.md");
        let qoder_agent = at(".qoder/agents/codebase-memory.md");
        let amazon_config = at(".aws/amazonq/agents/default.json");
        let pi_instructions = at(".pi/agent/AGENTS.md");
        let pi_skill = at(".pi/agent/skills/codebase-memory/SKILL.md");
        let pi_mcp = at(".pi/agent/mcp.json");
        let roo_config = at("explicit/roo.json");
        let cody_config = at("explicit/cody.json");
        let binary = legacy_binary(home);
        write(&qoder_settings, "{\"theme\":\"dark\"}\n");
        write(&amazon_config, "{\"keep\":\"amazon\"}\n");
        write(&roo_config, "{\"keep\":\"roo\"}\n");
        write(&cody_config, "{\"keep\":\"cody\"}\n");

        let plan = plan_json(home, &binary).expect("a receipt");
        let root = parsed(&plan);
        // Neither client has a plugin directory, so a planned path under
        // one would be invented.
        for invented in [
            at(".qoder/plugins/"),
            at(".pi/agent/plugins/"),
            "plugin_files".to_owned(),
        ] {
            assert!(!plan.contains(&invented), "{invented} in {plan}");
        }
        for (key, path) in [
            ("config_files_planned", &qoder_settings),
            ("config_files_planned", &amazon_config),
            ("config_files_planned", &roo_config),
            ("config_files_planned", &cody_config),
            ("instruction_files_planned", &pi_instructions),
            ("skill_files_planned", &pi_skill),
            ("skill_files_planned", &qoder_skill),
            ("agent_files_planned", &qoder_agent),
        ] {
            assert!(lists(&root, key, path), "no {path} in {key}: {plan}");
        }
        assert!(
            root["hooks_planned"].as_array().is_some_and(|hooks| {
                hooks.iter().any(|hook| {
                    hook["agent"] == "Qoder CLI"
                        && hook["path"] == qoder_settings.as_str()
                })
            }),
            "{plan}"
        );
        assert!(!lists(&root, "config_files_planned", &pi_mcp), "{plan}");

        let pass = install(home, &binary, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        let settings = read(&qoder_settings);
        let qoder = parsed(&settings);
        assert!(settings.contains("\"theme\""), "{settings}");
        assert!(
            qoder["mcpServers"].get("codebase-memory-mcp").is_some(),
            "{settings}"
        );
        for event in ["SessionStart", "SubagentStart", "PostToolUse"] {
            assert_eq!(
                qoder["hooks"][event].as_array().map(Vec::len),
                Some(1),
                "{event}: {settings}"
            );
        }
        assert_has(
            &qoder_settings,
            &[
                "hook-augment",
                "--dialect qoder",
                "startup|resume|clear|compact|new",
                "\"Read\"",
            ],
        );
        assert_lacks(
            &qoder_settings,
            &["UserPromptSubmit", "plugin", "permission", "allowlist"],
        );

        let graph_terms = ["codebase-memory", "search_graph", "trace_path"];
        assert_has(&qoder_skill, &graph_terms);
        assert_has(
            &qoder_agent,
            &[
                "name: codebase-memory",
                "description:",
                "tools: Read,Grep,Glob,mcp__mori-graph__",
                "mcp__mori-graph__check_index_coverage",
                "search_graph",
                "trace_path",
                "mcpServers:",
                "- mori-graph",
            ],
        );
        assert_lacks(
            &qoder_agent,
            &["Bash", "Edit", "Write", "permission", "plugin", "@mcp"],
        );
        assert_has(&pi_instructions, &graph_terms);
        assert_has(&pi_skill, &graph_terms);

        for config in [&amazon_config, &roo_config, &cody_config] {
            assert_has(config, &["codebase-memory-mcp", &binary]);
        }
        assert!(!exists(&pi_mcp));

        // Uninstall must leave an entry and a hook the user changed.
        let modified_binary = format!("X{}", &binary[1..]);
        write(
            &cody_config,
            &read(&cody_config).replacen(&binary, &modified_binary, 1),
        );
        let modified_agent = concat!(
            "---\nname: codebase-memory\n",
            "description: User-owned Qoder agent.\n---\n",
        );
        write(&qoder_agent, modified_agent);
        let mut settings = read(&qoder_settings);
        let dialect = settings.find("--dialect qoder").unwrap();
        let mut command = settings[..dialect].rfind(&binary).unwrap();
        if settings[..command].ends_with('\'') {
            command -= 1;
        }
        settings.insert_str(command, "printf foreign; ");
        write(&qoder_settings, &settings);

        let pass = uninstall_all(home);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        let settings = read(&qoder_settings);
        let qoder = parsed(&settings);
        assert!(
            qoder["mcpServers"].get("codebase-memory-mcp").is_none(),
            "{settings}"
        );
        assert!(settings.contains("printf foreign; "), "{settings}");
        assert_eq!(settings.matches("--dialect qoder").count(), 1);
        assert!(!exists(&qoder_skill));
        assert_eq!(read(&qoder_agent), modified_agent);

        assert_has(&amazon_config, &["amazon"]);
        assert_lacks(&amazon_config, &["codebase-memory-mcp"]);
        assert_has(&roo_config, &["roo"]);
        assert_lacks(&roo_config, &["codebase-memory-mcp"]);
        assert_has(&cody_config, &["codebase-memory-mcp", &modified_binary]);
        assert!(!exists(&pi_instructions));
        assert!(!exists(&pi_skill));
    });
}

// C: cli_claude_lifecycle_hooks_delegate_to_augmenter
#[test]
fn claude_lifecycle_hook_scripts_call_the_augmenter_with_timeouts() {
    isolated(&[], |home| {
        mkdirs(home, &[".claude"]);
        write(&format!("{home}/.claude.json"), "{}\n");
        let binary = "/opt/codebase memory/bin/codebase-memory-mcp";
        install(home, binary, false, false);

        for script in &HOOK_SCRIPTS[1..] {
            let path = format!("{home}/.claude/hooks/{script}");
            assert_has(&path, &[binary, "hook-augment"]);
            assert_lacks(&path, &["cat <<"]);
        }
        let settings = read(&format!("{home}/.claude/settings.json"));
        let session = settings.find("\"SessionStart\"").expect("SessionStart");
        let subagent =
            settings.find("\"SubagentStart\"").expect("SubagentStart");
        let timeout = "\"timeout\": 5";
        let session_timeout = settings[session..].find(timeout);
        assert!(
            session_timeout.is_some_and(|at| session + at < subagent),
            "{settings}"
        );
        assert!(settings[subagent..].contains(timeout), "{settings}");
    });
}

// C: cli_vscode_only_installs_copilot_durable_context
#[test]
fn vscode_alone_gets_copilot_context_without_a_copilot_cli_config() {
    let envs: &[(&str, &str)] = if cfg!(windows) {
        APPDATA
    } else if cfg!(target_os = "macos") {
        &[]
    } else {
        &[("XDG_CONFIG_HOME", "{home}/.config")]
    };
    isolated(envs, |home| {
        mkdirs(
            home,
            &[if cfg!(target_os = "macos") {
                "Library/Application Support/Code/User"
            } else if cfg!(windows) {
                "AppData/Roaming/Code/User"
            } else {
                ".config/Code/User"
            }],
        );
        let binary = legacy_binary(home);
        install(home, &binary, false, false);
        let pass = install(home, &binary, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);

        let at = |relative: &str| format!("{home}/.copilot/{relative}");
        let hook_path = at("hooks/codebase-memory-mcp.json");
        let skill_path = at("skills/codebase-memory/SKILL.md");
        let agent_path = at("agents/codebase-memory.agent.md");
        assert_has(
            &hook_path,
            &["sessionStart", "subagentStart", "--dialect copilot"],
        );
        assert_has(&skill_path, &["search_graph"]);
        assert_has(&agent_path, &["search_graph", "tools:"]);
        assert!(!exists(&at("mcp-config.json")));
        assert!(!exists(&at("copilot-instructions.md")));

        let modified = "user-modified-vscode-agent\n";
        write(&agent_path, modified);
        let pass = uninstall_all(home);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert!(!exists(&hook_path));
        assert!(!exists(&skill_path));
        assert_eq!(read(&agent_path), modified);
    });
}

// C: cli_upgrade_migrates_released_claude_hook_scripts
#[test]
fn released_claude_hook_scripts_are_replaced_and_hooks_run_the_binary() {
    isolated(&[], |home| {
        let hooks_dir = format!("{home}/.claude/hooks");
        let gate_path = format!("{hooks_dir}/cbm-code-discovery-gate");
        let session_path = format!("{hooks_dir}/cbm-session-reminder");
        let subagent_path = format!("{hooks_dir}/cbm-subagent-reminder");
        write(&format!("{home}/.claude.json"), "{}\n");
        let released_gate = released_gate_script(OPT_BINARY);
        write(&gate_path, &released_gate);
        write(&session_path, RELEASED_SESSION_SCRIPT);
        write(&subagent_path, RELEASED_SUBAGENT_SCRIPT);

        let pass = install(home, OPT_BINARY, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);

        for (path, released) in [
            (&gate_path, released_gate.as_str()),
            (&session_path, RELEASED_SESSION_SCRIPT),
            (&subagent_path, RELEASED_SUBAGENT_SCRIPT),
        ] {
            let script = std::fs::read_to_string(path);
            assert!(script.is_ok_and(|text| text != released), "{path}");
        }
        let settings = read(&format!("{home}/.claude/settings.json"));
        let root = parsed(&settings);
        let count = |event: &str, matcher: &str| {
            exec_hooks(&root, event, matcher, OPT_BINARY, "hook-augment")
        };
        let registered = count("PreToolUse", "Grep|Glob|Bash")
            + count("PostToolUse", "Read|mcp__.*codebase-memory-mcp__.*")
            + count("SubagentStart", "*")
            + ["startup", "resume", "clear", "compact"]
                .map(|matcher| count("SessionStart", matcher))
                .iter()
                .sum::<usize>();
        assert_eq!(registered, 7, "{settings}");
        for script in [
            "cbm-code-discovery-gate",
            "cbm-session-reminder",
            "cbm-subagent-reminder",
        ] {
            assert!(!settings.contains(script), "{script} in {settings}");
        }
    });
}

// C: cli_upgrade_preserves_near_legacy_claude_hook_script
#[test]
fn a_changed_released_hook_script_is_left_alone_and_unregistered() {
    isolated(&[], |home| {
        let gate_path = format!("{home}/.claude/hooks/cbm-code-discovery-gate");
        write(&format!("{home}/.claude.json"), "{}\n");
        let modified =
            format!("{}# user change\n", released_gate_script(OPT_BINARY));
        write(&gate_path, &modified);

        install(home, OPT_BINARY, false, false);

        assert_eq!(read(&gate_path), modified);
        let settings = read(&format!("{home}/.claude/settings.json"));
        assert!(!settings.contains("cbm-code-discovery-gate"), "{settings}");
    });
}

// C: cli_uninstall_removes_claude_hook_scripts
#[test]
fn uninstall_removes_every_claude_hook_script_install_wrote() {
    isolated(&[], |home| {
        mkdirs(home, &[".claude"]);
        write(&format!("{home}/.claude.json"), "{}\n");
        install(home, &legacy_binary(home), false, false);

        let pass = uninstall_all(home);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        for script in HOOK_SCRIPTS {
            let path = format!("{home}/.claude/hooks/{script}");
            assert!(std::fs::symlink_metadata(&path).is_err(), "{path}");
        }
    });
}

// C: cli_windows_claude_hook_scripts_migrate_and_uninstall_all_owned_shapes
#[cfg(windows)]
#[test]
fn windows_migrates_and_removes_every_owned_hook_script_shape() {
    let envs = [
        ("CLAUDE_CONFIG_DIR", "{home}/.claude"),
        ("APPDATA", "{home}/AppData/Roaming"),
    ];
    isolated(&envs, |home| {
        const LEGACY: [&str; 3] = [
            "cbm-code-discovery-gate",
            "cbm-session-reminder",
            "cbm-subagent-reminder",
        ];
        let hooks_dir = format!("{home}/.claude/hooks");
        let in_hooks = |name: &str| format!("{hooks_dir}/{name}");
        let binary = legacy_binary(home);
        write(&format!("{home}/.claude/.claude.json"), "{}\n");

        let pass = install(home, &binary, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        let current = HOOK_SCRIPTS.map(|name| read(&in_hooks(name)));
        // Current script text under the old names is still ours.
        let seed_legacy = || {
            for (name, script) in LEGACY.iter().zip(&current) {
                assert!(!script.is_empty(), "{name}");
                write(&in_hooks(name), script);
            }
        };

        seed_legacy();
        let pass = install(home, &binary, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        for (legacy, name) in LEGACY.iter().zip(HOOK_SCRIPTS) {
            assert!(!exists(&in_hooks(legacy)), "{legacy}");
            assert!(exists(&in_hooks(name)), "{name}");
        }

        let released = [
            released_gate_script(&binary),
            RELEASED_SESSION_SCRIPT.to_owned(),
            RELEASED_SUBAGENT_SCRIPT.to_owned(),
        ];
        for (legacy, script) in LEGACY.iter().zip(&released) {
            write(&in_hooks(legacy), script);
        }
        let pass = install(home, &binary, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        for legacy in LEGACY {
            assert!(!exists(&in_hooks(legacy)), "{legacy}");
        }

        seed_legacy();
        let pass = uninstall_all(home);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        for name in LEGACY.iter().chain(&HOOK_SCRIPTS) {
            assert!(!exists(&in_hooks(name)), "{name}");
        }
    });
}

// C: cli_install_preserves_hook_entries_when_scripts_unowned_issue1387
#[cfg(unix)]
#[test]
fn install_keeps_hook_entries_whose_scripts_are_not_ours() {
    // A manual install: BIN is outside the managed target, so the bytes
    // match no current or released script.
    const UNOWNED_GATE: &str = concat!(
        "#!/usr/bin/env bash\n",
        "# codebase-memory-mcp search augmenter (Claude Code PreToolUse).\n",
        "BIN=\"/opt/tools/cbm/codebase-memory-mcp\"\n",
        "[ -x \"$BIN\" ] || exit 0\n",
        "\"$BIN\" hook-augment 2>/dev/null\n",
        "exit 0\n",
    );
    // A session reminder with a line the user added.
    const UNOWNED_SESSION: &str = concat!(
        "#!/usr/bin/env bash\n",
        "# SessionStart hook: remind agent to use codebase-memory-mcp tools.\n",
        "echo my-extra-team-reminder\n",
    );
    const SETTINGS: &str = concat!(
        "{\n",
        "  \"hooks\": {\n",
        "    \"PreToolUse\": [\n",
        "      {\"matcher\": \"Grep|Glob\", \"hooks\": [{\"type\": \"command\", ",
        "\"command\": \"~/.claude/hooks/cbm-code-discovery-gate\", ",
        "\"timeout\": 5}]},\n",
        "      {\"matcher\": \"Bash\", \"hooks\": [{\"type\": \"command\", ",
        "\"command\": \"/usr/local/bin/my-own-guard\"}]}\n",
        "    ],\n",
        "    \"SessionStart\": [\n",
        "      {\"matcher\": \"startup\", \"hooks\": [{\"type\": \"command\", ",
        "\"command\": \"~/.claude/hooks/cbm-session-reminder\"}]},\n",
        "      {\"matcher\": \"resume\", \"hooks\": [{\"type\": \"command\", ",
        "\"command\": \"~/.claude/hooks/cbm-session-reminder\"}]},\n",
        "      {\"matcher\": \"clear\", \"hooks\": [{\"type\": \"command\", ",
        "\"command\": \"~/.claude/hooks/cbm-session-reminder\"}]},\n",
        "      {\"matcher\": \"compact\", \"hooks\": [{\"type\": \"command\", ",
        "\"command\": \"~/.claude/hooks/cbm-session-reminder\"}]}\n",
        "    ]\n",
        "  }\n",
        "}\n",
    );
    isolated(&[], |home| {
        let gate = format!("{home}/.claude/hooks/cbm-code-discovery-gate");
        let session = format!("{home}/.claude/hooks/cbm-session-reminder");
        let settings = format!("{home}/.claude/settings.json");
        write(&gate, UNOWNED_GATE);
        write(&session, UNOWNED_SESSION);
        write(&settings, SETTINGS);

        let pass = install(home, "/opt/other/codebase-memory-mcp", false, false);

        // The refused rewrites are reported, not silent.
        assert!(!pass.ok, "{}{}", pass.out, pass.err);
        assert_has(
            &settings,
            &[
                "~/.claude/hooks/cbm-code-discovery-gate",
                "Grep|Glob",
                "/usr/local/bin/my-own-guard",
                "\"startup\"",
                "\"resume\"",
                "\"clear\"",
                "\"compact\"",
                "~/.claude/hooks/cbm-session-reminder",
            ],
        );
        assert_eq!(read(&gate), UNOWNED_GATE);
        assert_eq!(read(&session), UNOWNED_SESSION);
    });
}

// C: cli_installer_follows_symlinked_agent_roots_only_for_trusted_owners
// Only root can plant a link owned by another account, so both refusal legs
// run only as root. The follow leg runs everywhere.
#[cfg(unix)]
#[test]
fn installer_follows_a_symlinked_agent_root_only_for_trusted_owners() {
    use std::os::unix::fs::{chown, lchown, symlink};

    isolated(&[], |home| {
        let targets =
            ["own", "foreign", "user"].map(|name| format!("{home}-{name}"));
        for target in &targets {
            let _ = std::fs::remove_dir_all(target);
            std::fs::create_dir(target).unwrap();
        }
        let [own, foreign, user] = &targets;
        let qoder_link = format!("{home}/.qoder");
        symlink(own, &qoder_link).unwrap();
        program(home, "qodercli");
        let landed = |target: &str| {
            [
                format!("{target}/settings.json"),
                format!("{target}/skills/codebase-memory/SKILL.md"),
            ]
            .map(|path| Path::new(&path).is_file())
        };

        let own_pass = install(home, OPT_BINARY, false, false);
        let followed = landed(own) == [true, true];

        // SAFETY: geteuid takes no arguments and cannot fail.
        let root = unsafe { libc::geteuid() } == 0;
        // The same root, now a link some other account planted.
        let mut foreign_refused = true;
        if root {
            std::fs::remove_file(&qoder_link).unwrap();
            symlink(foreign, &qoder_link).unwrap();
            lchown(&qoder_link, Some(65534), Some(65534)).unwrap();
            let pass = install(home, OPT_BINARY, false, false);
            foreign_refused = !pass.ok && landed(foreign) == [false, false];
        }
        // A root-run install into another account's home: home, link and
        // target belong to that account, and root trusts only root's links.
        let mut user_refused = true;
        if root {
            const LINKED_HOME_UID: u32 = 65533;
            let owner = (Some(LINKED_HOME_UID), Some(LINKED_HOME_UID));
            std::fs::remove_file(&qoder_link).unwrap();
            symlink(user, &qoder_link).unwrap();
            lchown(&qoder_link, owner.0, owner.1).unwrap();
            chown(user, owner.0, owner.1).unwrap();
            chown(home, owner.0, owner.1).unwrap();
            let pass = install(home, OPT_BINARY, false, false);
            user_refused = !pass.ok && landed(user) == [false, false];
        }

        for target in &targets {
            let _ = std::fs::remove_dir_all(target);
        }
        assert!(own_pass.ok, "{}{}", own_pass.out, own_pass.err);
        assert!(followed, "{}{}", own_pass.out, own_pass.err);
        assert!(foreign_refused);
        assert!(user_refused);
    });
}

// C: cli_claude_hook_commands_use_exec_form_with_custom_config_dir
#[cfg(unix)]
#[test]
fn claude_hooks_keep_a_custom_config_dir_out_of_the_commands() {
    const CONFIG_DIR: &str = "{home}/custom claude;$(touch cbm-hook-path-pwned)";
    isolated(&[("CLAUDE_CONFIG_DIR", CONFIG_DIR)], |home| {
        let config_dir = CONFIG_DIR.replace("{home}", home);
        write(&format!("{config_dir}/.claude.json"), "{}\n");

        install(home, OPT_BINARY, false, false);

        let settings = read(&format!("{config_dir}/settings.json"));
        let root = parsed(&settings);
        let count = |event: &str, matcher: &str| {
            exec_hooks(&root, event, matcher, OPT_BINARY, "hook-augment")
        };
        let owned = count("PreToolUse", "Grep|Glob|Bash")
            + count("PostToolUse", "Read|mcp__.*codebase-memory-mcp__.*")
            + count("SubagentStart", "*")
            + ["startup", "resume", "clear", "compact"]
                .map(|matcher| count("SessionStart", matcher))
                .iter()
                .sum::<usize>();
        assert_eq!(owned, 7, "{settings}");
        for absent in [
            config_dir.as_str(),
            "cbm-code-discovery-gate",
            "cbm-session-reminder",
            "cbm-subagent-reminder",
        ] {
            assert!(!settings.contains(absent), "{absent}\n{settings}");
        }
    });
}

// C: cli_claude_user_scope_avoids_nested_mcp_json
#[test]
fn claude_plan_targets_the_user_config_not_a_nested_mcp_json() {
    isolated(&[], |home| {
        mkdirs(home, &[".claude"]);
        write(&format!("{home}/.claude.json"), "{}\n");
        let plan = plan_json(home, BINARY).unwrap_or_default();
        assert!(plan.contains("/.claude.json"), "{plan}");
        assert!(!plan.contains("/.claude/.mcp.json"), "{plan}");
    });
}
