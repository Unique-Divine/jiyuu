//! Whole install and uninstall passes over the additional agents, converted
//! from the C suite. Test names end up in the scratch home path, which the
//! configs embed, so a name must not contain a string its test forbids.

use crate::client_config::build_copilot_hook_manifest;
use crate::install::engine::sandbox::{
    Pass, install, isolated, plan_json, read, uninstall, write,
};
use serde_json::{Value, json};

const SERVER: &str = "codebase-memory-mcp";
const SLUGS: [&str; 3] = [
    "codebase-memory-scout",
    "codebase-memory",
    "codebase-memory-auditor",
];
const TIERS: [&str; 3] = ["Tier 1", "Tier 2", "Tier 3"];
const WITHHELD_TOOLS: [&str; 4] = [
    "index_repository",
    "delete_project",
    "manage_adr",
    "ingest_traces",
];

/// The path `mori uninstall` derives for the binary it removes.
fn installed_binary(home: &str) -> String {
    let leaf = if cfg!(windows) {
        "codebase-memory-mcp.exe"
    } else {
        "codebase-memory-mcp"
    };
    format!("{home}/.local/bin/{leaf}")
}

fn exists(path: &str) -> bool {
    std::path::Path::new(path).exists()
}

fn mkdir(path: &str) {
    std::fs::create_dir_all(path).unwrap();
}

fn json_file(path: &str) -> Value {
    serde_json::from_str(&read(path)).unwrap_or(Value::Null)
}

fn contains_all(text: &str, terms: &[&str]) -> bool {
    terms.iter().all(|term| text.contains(term))
}

fn assert_ok(pass: &Pass) {
    assert!(pass.ok, "{}{}", pass.out, pass.err);
}

/// Writes an executable file, so detection finds the program on `PATH`.
fn write_program(path: &str) {
    write(path, "#!/bin/sh\nexit 0\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(path, mode).unwrap();
    }
}

#[cfg(unix)]
fn owner_can_execute(path: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|state| state.permissions().mode() & 0o100 != 0)
}

/// Whether the plan receipt lists a hook for `agent` at `path`.
fn plan_has_hook(plan: &str, agent: &str, path: &str) -> bool {
    let plan: Value = serde_json::from_str(plan).unwrap();
    plan["hooks_planned"].as_array().is_some_and(|hooks| {
        hooks
            .iter()
            .any(|hook| hook["agent"] == agent && hook["path"] == path)
    })
}

const OPENHANDS_SETTINGS: &str = "{\n  \"language\": \"en\",\n  \
     \"mcp_config\": {\n    \"other-mcp\": {\"transport\": \"stdio\", \
     \"command\": \"/opt/other\", \"enabled\": false}\n  },\n  \
     \"llm_model\": \"gpt-x\"\n}\n";
const OPENHANDS_DEFAULT_PROFILE: &str = "{\n  \"name\": \"default\",\n  \
     \"mcp_server_refs\": null,\n  \"tools\": [\"bash\"]\n}\n";
const OPENHANDS_CUSTOM_PROFILE: &str =
    "{\"name\": \"custom\", \"mcp_server_refs\": [\"other-mcp\"]}\n";
const OPENHANDS_NOTE: &str = "not a profile\n";

// C: cli_openhands_registers_settings_mcp_config_and_profile_refs_issue1826
#[test]
fn openhands_registers_settings_entry_and_profile_refs() {
    isolated(&[], |home| {
        let binary = installed_binary(home);
        let settings = format!("{home}/.openhands/settings.json");
        let profiles = format!("{home}/.openhands/agent-profiles");
        let default_profile = format!("{profiles}/default.json");
        let custom_profile = format!("{profiles}/custom.json");
        let note = format!("{profiles}/README.txt");
        write(&settings, OPENHANDS_SETTINGS);
        write(&default_profile, OPENHANDS_DEFAULT_PROFILE);
        write(&custom_profile, OPENHANDS_CUSTOM_PROFILE);
        write(&note, OPENHANDS_NOTE);

        install(home, &binary, false, false);

        assert_eq!(
            json_file(&settings)["mcp_config"][SERVER],
            json!({"transport": "stdio", "command": binary, "enabled": true})
        );
        let settings_after = read(&settings);
        assert!(
            contains_all(
                &settings_after,
                &[
                    "\"language\": \"en\"",
                    "\"llm_model\": \"gpt-x\"",
                    "\"other-mcp\": {\"transport\": \"stdio\", \"command\": \
                     \"/opt/other\", \"enabled\": false}",
                ]
            ),
            "{settings_after}"
        );
        assert_eq!(
            json_file(&default_profile)["mcp_server_refs"],
            json!([SERVER])
        );
        assert_eq!(
            json_file(&custom_profile)["mcp_server_refs"],
            json!(["other-mcp", SERVER])
        );
        let default_after = read(&default_profile);
        assert!(contains_all(
            &default_after,
            &["\"name\": \"default\"", "\"tools\": [\"bash\"]"]
        ));
        assert_eq!(read(&note), OPENHANDS_NOTE);
        assert!(contains_all(
            &read(&format!("{home}/.openhands/mcp.json")),
            &["mcpServers", SERVER, &binary]
        ));
        let custom_after = read(&custom_profile);

        install(home, &binary, false, false);
        assert_eq!(read(&settings), settings_after);
        assert_eq!(read(&default_profile), default_after);
        assert_eq!(read(&custom_profile), custom_after);

        assert_ok(&uninstall(home, &binary, false));
        assert_eq!(read(&settings), OPENHANDS_SETTINGS);
        assert_eq!(read(&custom_profile), OPENHANDS_CUSTOM_PROFILE);
        // The list was null before install; the editor cannot know that, so
        // an empty list is the minimal edit.
        assert_eq!(json_file(&default_profile)["mcp_server_refs"], json!([]));
        assert_eq!(read(&note), OPENHANDS_NOTE);
    });
}

// C: cli_openhands_creates_settings_and_skips_missing_profiles_issue1826
#[test]
fn openhands_creates_settings_and_invents_no_profile_directory() {
    isolated(&[], |home| {
        let binary = installed_binary(home);
        let settings = format!("{home}/.openhands/settings.json");
        mkdir(&format!("{home}/.openhands"));

        install(home, &binary, false, false);
        assert_eq!(
            json_file(&settings)["mcp_config"][SERVER],
            json!({"transport": "stdio", "command": binary, "enabled": true})
        );
        assert!(!exists(&format!("{home}/.openhands/agent-profiles")));

        assert_ok(&uninstall(home, &binary, false));
        let after = json_file(&settings);
        assert!(after.is_object(), "{after}");
        assert!(after["mcp_config"].get(SERVER).is_none(), "{after}");
    });
}

// C: cli_special_hook_failures_propagate_from_install_and_uninstall
#[test]
fn factory_hook_refusal_fails_install_and_uninstall() {
    isolated(&[], |home| {
        let hooks_path = format!("{home}/.factory/hooks.json");
        write(&hooks_path, "[]\n");

        let installed = install(home, "/opt/codebase-memory-mcp", false, false);
        let removed = uninstall(home, &installed_binary(home), false);

        assert_eq!(read(&hooks_path), "[]\n");
        // Factory hooks are withheld on Windows, so install never edits the
        // file there.
        assert_eq!(installed.ok, cfg!(windows), "{}", installed.err);
        assert!(!removed.ok, "{}{}", removed.out, removed.err);
    });
}

// C: cli_cline_data_dir_only_redirects_data_state
#[test]
fn cline_data_dir_redirects_only_the_ide_settings() {
    isolated(&[("CLINE_DATA_DIR", "{home}/custom-cline-data")], |home| {
        let cline_root = format!("{home}/.cline");
        let data_dir = format!("{home}/custom-cline-data");
        mkdir(&cline_root);
        mkdir(&data_dir);
        let cli_mcp = format!("{cline_root}/mcp.json");
        let ide_mcp = format!("{data_dir}/settings/cline_mcp_settings.json");
        let rules = format!("{cline_root}/rules/codebase-memory-mcp.md");
        let skill = format!("{cline_root}/skills/codebase-memory/SKILL.md");
        let wrong = [
            format!("{data_dir}/mcp.json"),
            format!("{data_dir}/rules/codebase-memory-mcp.md"),
            format!("{data_dir}/skills/codebase-memory/SKILL.md"),
        ];
        let suffix = if cfg!(windows) { ".ps1" } else { "" };
        let hook_paths =
            ["TaskStart", "TaskResume", "UserPromptSubmit", "PreCompact"]
                .map(|event| format!("{cline_root}/hooks/{event}{suffix}"));
        let user_hook = "#!/bin/sh\n# User-owned PreCompact hook.\n";
        write(&hook_paths[3], user_hook);
        let binary = installed_binary(home);

        let plan = plan_json(home, &binary).unwrap();
        assert!(
            contains_all(&plan, &[&cli_mcp, &ide_mcp, &rules, &skill]),
            "{plan}"
        );
        for path in wrong.iter().chain(&hook_paths) {
            assert!(!plan.contains(path.as_str()), "{path}\n{plan}");
        }

        assert_ok(&install(home, &binary, false, false));
        assert!(read(&cli_mcp).contains("codebase-memory"));
        assert!(read(&ide_mcp).contains("codebase-memory"));
        for path in [&rules, &skill] {
            assert!(
                contains_all(&read(path), &["codebase-memory", "search_graph"]),
                "{path}"
            );
        }
        for path in wrong.iter().chain(&hook_paths[..3]) {
            assert!(!exists(path), "{path}");
        }
        assert_eq!(read(&hook_paths[3]), user_hook);

        assert_ok(&uninstall(home, &binary, false));
        assert!(!exists(&skill));
        assert_eq!(read(&hook_paths[3]), user_hook);
        for path in &hook_paths[..3] {
            assert!(!exists(path), "{path}");
        }
    });
}

// C: cli_tiered_vibe_installs_matching_agent_prompt_sets
#[test]
fn vibe_installs_and_removes_three_agent_and_prompt_pairs() {
    isolated(&[("VIBE_HOME", "{home}/vibe")], |home| {
        let vibe_home = format!("{home}/vibe");
        mkdir(&vibe_home);
        let agent_paths =
            SLUGS.map(|slug| format!("{vibe_home}/agents/{slug}.toml"));
        let prompt_paths =
            SLUGS.map(|slug| format!("{vibe_home}/prompts/{slug}.md"));

        let plan = plan_json(home, "/opt/codebase-memory-mcp").unwrap();
        assert!(plan.contains("\"prompt_files_planned\""), "{plan}");
        for path in agent_paths.iter().chain(&prompt_paths) {
            assert!(plan.contains(path.as_str()), "{path}\n{plan}");
        }

        assert_ok(&install(home, "/opt/codebase-memory-mcp", false, false));
        for (i, slug) in SLUGS.iter().enumerate() {
            let agent = read(&agent_paths[i]);
            let prompt = read(&prompt_paths[i]);
            assert!(
                contains_all(
                    &agent,
                    &[
                        &format!("system_prompt_id = \"{slug}\""),
                        "check_index_coverage",
                    ]
                ),
                "{agent}"
            );
            assert!(
                contains_all(&prompt, &[TIERS[i], "check_index_coverage"]),
                "{prompt}"
            );
            for tool in WITHHELD_TOOLS {
                assert!(!agent.contains(tool), "{tool}\n{agent}");
            }
        }

        assert_ok(&uninstall(home, &installed_binary(home), false));
        for path in agent_paths.iter().chain(&prompt_paths) {
            assert!(!exists(path), "{path}");
        }
    });
}

// C: cli_tiered_grok_installs_profiles_and_withholds_hooks
#[test]
fn grok_installs_table_rules_skill_and_agents_without_hooks() {
    isolated(&[("GROK_HOME", "{home}/grok")], |home| {
        let grok_home = format!("{home}/grok");
        let config_path = format!("{grok_home}/config.toml");
        let rules_path = format!("{grok_home}/rules/codebase-memory.md");
        let skill_path = format!("{grok_home}/skills/codebase-memory/SKILL.md");
        // A user table that must survive both install and uninstall.
        write(&config_path, "[cli]\ninstaller = \"internal\"\n");
        let agent_paths =
            SLUGS.map(|slug| format!("{grok_home}/agents/{slug}.md"));

        assert_ok(&install(home, "/opt/codebase-memory-mcp", false, false));
        let config = read(&config_path);
        assert!(
            contains_all(
                &config,
                &[
                    "[mcp_servers.codebase-memory-mcp]",
                    "command = \"/opt/codebase-memory-mcp\"",
                    "args = []",
                    "installer = \"internal\"",
                ]
            ),
            "{config}"
        );
        assert!(contains_all(
            &read(&rules_path),
            &["search_graph", "trace_path", "check_index_coverage"]
        ));
        assert!(contains_all(
            &read(&skill_path),
            &["name: codebase-memory", "search_graph"]
        ));
        for (i, slug) in SLUGS.iter().enumerate() {
            let agent = read(&agent_paths[i]);
            assert!(
                contains_all(
                    &agent,
                    &[
                        &format!("name: {slug}\n"),
                        TIERS[i],
                        "tools: read_file, grep, list_dir, search_tool, \
                         use_tool",
                        "mcpInheritance:\n  named:\n    - mori-graph",
                        "mori-graph__check_index_coverage",
                    ]
                ),
                "{agent}"
            );
            for tool in WITHHELD_TOOLS {
                assert!(!agent.contains(tool), "{tool}\n{agent}");
            }
        }
        assert!(!exists(&format!("{grok_home}/hooks")));
        assert_eq!(
            config.matches("[mcp_servers.codebase-memory-mcp]").count(),
            1,
            "{config}"
        );

        assert_ok(&uninstall(home, &installed_binary(home), false));
        for path in &agent_paths {
            assert!(!exists(path), "{path}");
        }
        assert!(!exists(&skill_path));
        let after = read(&config_path);
        assert!(!after.contains(SERVER), "{after}");
        assert!(after.contains("installer = \"internal\""), "{after}");
        assert!(!read(&rules_path).contains("search_graph"));
    });
}

// C: cli_grok_mcp_preserves_foreign_table
#[test]
fn grok_install_leaves_a_foreign_same_name_table_untouched() {
    isolated(&[], |home| {
        let config_path = format!("{home}/.grok/config.toml");
        // A second header of the same name would make Grok reject the file.
        let foreign = "[mcp_servers.codebase-memory-mcp]\n\
             url = \"https://mcp.example.com/mcp\"\n\
             headers = { \"Authorization\" = \"Bearer ${TOKEN}\" }\n";
        write(&config_path, foreign);

        install(home, "/opt/codebase-memory-mcp", false, false);
        assert_eq!(read(&config_path), foreign);
    });
}

// C: cli_hermes_stable_shell_context_contract
#[test]
fn hermes_merges_one_shell_hook_and_removes_only_its_own() {
    isolated(&[], |home| {
        let config_path = format!("{home}/.hermes/config.yaml");
        let binary = installed_binary(home);
        write(
            &config_path,
            "theme: solarized\nhooks:\n  post_llm_call:\n    - command: \
             \"/usr/bin/user-hermes-hook\"\n",
        );

        let plan = plan_json(home, &binary).unwrap();
        assert!(plan_has_hook(&plan, "Hermes", &config_path), "{plan}");

        assert_ok(&install(home, &binary, false, false));
        assert_ok(&install(home, &binary, false, false));
        let installed = read(&config_path);
        assert!(
            contains_all(
                &installed,
                &[
                    "theme: solarized",
                    "/usr/bin/user-hermes-hook",
                    "pre_llm_call:",
                    &binary,
                    "hook-augment",
                    "--dialect hermes",
                ]
            ),
            "{installed}"
        );
        assert_eq!(installed.matches("pre_llm_call:").count(), 1);
        assert_eq!(installed.matches("hook-augment").count(), 1);
        // The hook must not grant itself consent.
        assert!(!installed.contains("hooks_auto_accept"), "{installed}");
        assert!(!installed.contains("allowlist"), "{installed}");
        assert!(!exists(&format!(
            "{home}/.hermes/shell-hooks-allowlist.json"
        )));

        assert_ok(&uninstall(home, &binary, false));
        let after_exact = read(&config_path);
        assert!(
            contains_all(
                &after_exact,
                &["theme: solarized", "/usr/bin/user-hermes-hook"]
            ),
            "{after_exact}"
        );
        assert!(!after_exact.contains("pre_llm_call:"), "{after_exact}");
        assert!(!after_exact.contains("hook-augment"), "{after_exact}");

        assert_ok(&install(home, &binary, false, false));
        let modified = read(&config_path);
        assert!(modified.contains("--dialect hermes"), "{modified}");
        write(
            &config_path,
            &modified.replacen("--dialect hermes", "--dialect xermes", 1),
        );
        assert_ok(&uninstall(home, &binary, false));
        let after_modified = read(&config_path);
        assert!(
            contains_all(
                &after_modified,
                &["--dialect xermes", "/usr/bin/user-hermes-hook"]
            ),
            "{after_modified}"
        );
    });
}

// C: cli_hermes_hook_reinstalls_after_uninstall_empties_hooks
#[test]
fn hermes_reinstalls_after_uninstall_left_an_empty_mapping() {
    isolated(&[], |home| {
        let config_path = format!("{home}/.hermes/config.yaml");
        let binary = installed_binary(home);
        write(&config_path, "theme: solarized\n");

        assert_ok(&install(home, &binary, false, false));
        let installed = read(&config_path);
        assert_eq!(installed.matches("pre_llm_call:").count(), 1);
        assert_eq!(installed.matches("hook-augment").count(), 1);

        assert_ok(&uninstall(home, &binary, false));
        let emptied = read(&config_path);
        assert!(emptied.contains("theme: solarized\n"), "{emptied}");
        assert_eq!(emptied.matches("hooks: {}\n").count(), 1, "{emptied}");
        assert!(!emptied.contains("pre_llm_call"), "{emptied}");
        assert!(!emptied.contains("hook-augment"), "{emptied}");

        // Both editors must accept the explicit empty mapping.
        assert_ok(&uninstall(home, &binary, false));
        assert_eq!(read(&config_path), emptied);
        assert_ok(&install(home, &binary, false, false));
        assert_eq!(read(&config_path), installed);
    });
}

// C: cli_hermes_hook_cycle_keeps_foreign_pre_llm_hook
#[test]
fn hermes_cycle_keeps_a_user_hook_in_the_shared_sequence() {
    isolated(&[], |home| {
        let original = "theme: solarized\nmcp_servers: {}\nhooks:\n  \
             pre_llm_call:\n    - command: \"/usr/bin/user-hermes-hook\"\n";
        let config_path = format!("{home}/.hermes/config.yaml");
        let binary = installed_binary(home);
        write(&config_path, original);

        assert_ok(&install(home, &binary, false, false));
        let installed = read(&config_path);
        assert_eq!(
            installed.matches("/usr/bin/user-hermes-hook").count(),
            1,
            "{installed}"
        );
        assert_eq!(installed.matches("pre_llm_call:").count(), 1);
        assert_eq!(installed.matches("hook-augment").count(), 1);

        assert_ok(&uninstall(home, &binary, false));
        assert_eq!(read(&config_path), original);
        assert_ok(&install(home, &binary, false, false));
        assert_eq!(read(&config_path), installed);
    });
}

// C: cli_fresh_cli_only_yaml_and_toml_agents_create_parent_dirs
#[test]
fn programs_found_only_on_path_get_their_config_directories() {
    isolated(&[], |home| {
        for program in ["hermes", "goose", "vibe"] {
            write_program(&format!("{home}/bin/{program}"));
        }
        install(home, "/usr/local/bin/codebase-memory-mcp", false, false);

        // Native Windows Hermes defaults to %LOCALAPPDATA%\hermes.
        let (hermes, goose) = if cfg!(windows) {
            (
                "AppData/Local/hermes/config.yaml",
                "AppData/Roaming/Block/goose/config/config.yaml",
            )
        } else {
            (".hermes/config.yaml", ".config/goose/config.yaml")
        };
        for (path, section, entry) in [
            (hermes, "mcp_servers:", "codebase-memory-mcp:"),
            (goose, "extensions:", "codebase-memory-mcp:"),
            (".vibe/config.toml", "[[mcp_servers]]", SERVER),
        ] {
            let text = read(&format!("{home}/{path}"));
            assert!(contains_all(&text, &[section, entry]), "{path}\n{text}");
        }
    });
}

// C: cli_augment_installs_session_context_and_subagent
#[test]
fn augment_installs_and_removes_hooks_scripts_and_subagents() {
    isolated(&[], |home| {
        let augment_dir = format!("{home}/.augment");
        let binary = installed_binary(home);
        mkdir(&augment_dir);
        write_program(&binary);

        let install_pass = install(home, &binary, false, false);

        let settings_path = format!("{augment_dir}/settings.json");
        let rule_path = format!("{augment_dir}/rules/codebase-memory.md");
        let [scout_path, agent_path, auditor_path] =
            SLUGS.map(|slug| format!("{augment_dir}/agents/{slug}.md"));
        let script = if cfg!(windows) { "ps1" } else { "sh" };
        let session_script_path =
            format!("{augment_dir}/hooks/codebase-memory-session.{script}");
        let coverage_script_path =
            format!("{augment_dir}/hooks/codebase-memory-coverage.{script}");
        let settings = read(&settings_path);
        assert!(
            contains_all(
                &settings,
                &[
                    "mcpServers",
                    SERVER,
                    &binary,
                    "SessionStart",
                    "\"timeout\": 5000",
                    "PostToolUse",
                    "\"matcher\": \"view\"",
                ]
            ),
            "{settings}"
        );
        assert_eq!(settings.matches("\"matcher\"").count(), 1, "{settings}");
        assert!(contains_all(
            &read(&rule_path),
            &["search_graph", "subagent"]
        ));
        let agent = read(&agent_path);
        assert!(
            contains_all(
                &agent,
                &[
                    "name: codebase-memory",
                    "graph project",
                    "must not call or claim access to MCP",
                    "coverage evidence with ranges/reasons",
                ]
            ),
            "{agent}"
        );
        let session_script = read(&session_script_path);
        assert!(
            contains_all(
                &session_script,
                &[&binary, "hook-augment", "SessionStart"]
            ),
            "{session_script}"
        );
        let coverage_script = read(&coverage_script_path);
        assert!(
            contains_all(
                &coverage_script,
                &[&binary, "hook-augment", "--dialect augment"]
            ),
            "{coverage_script}"
        );
        #[cfg(unix)]
        {
            assert!(owner_can_execute(&session_script_path));
            assert!(owner_can_execute(&coverage_script_path));
        }
        assert!(contains_all(
            &read(&scout_path),
            &[
                "name: codebase-memory-scout",
                "Scout handoff",
                "must not call or claim access to MCP",
            ]
        ));
        assert!(contains_all(
            &read(&auditor_path),
            &[
                "name: codebase-memory-auditor",
                "Auditor handoff",
                "coverage evidence with ranges/reasons",
            ]
        ));

        let plan = plan_json(home, &binary).unwrap();
        assert!(
            contains_all(
                &plan,
                &[
                    &settings_path,
                    &rule_path,
                    &scout_path,
                    &agent_path,
                    &auditor_path,
                    &session_script_path,
                    &coverage_script_path,
                    "augment-auggie",
                ]
            ),
            "{plan}"
        );

        // The C passes `-n` here, which declines prompts; it is a real
        // uninstall, not a dry run.
        let uninstall_pass = uninstall(home, &binary, false);
        let settings_after = read(&settings_path);
        assert!(!settings_after.contains(SERVER), "{settings_after}");
        assert!(!settings_after.contains("SessionStart"), "{settings_after}");
        for path in [
            &agent_path,
            &scout_path,
            &auditor_path,
            &session_script_path,
            &coverage_script_path,
        ] {
            assert!(!exists(path), "{path}");
        }
        assert_ok(&install_pass);
        assert_ok(&uninstall_pass);
    });
}

/// A home where Copilot CLI is detected and a manifest of our name holds
/// `manifest`. Without detection neither pass would reach the manifest.
fn copilot_home_with_manifest(home: &str, manifest: &str) -> String {
    let manifest_path =
        format!("{home}/.copilot/hooks/codebase-memory-mcp.json");
    write(&format!("{home}/.copilot/mcp-config.json"), "{}\n");
    write(&manifest_path, manifest);
    manifest_path
}

const COPILOT_USER_MANIFEST: &str = "{\"version\":1,\"hooks\":{\"sessionStart\":\
     [{\"type\":\"command\",\"bash\":\"user-hook\"}]},\"owner\":\"user\"}\n";

// C: cli_copilot_install_preserves_foreign_named_manifest
#[test]
fn copilot_install_keeps_a_user_manifest_of_our_name() {
    isolated(&[], |home| {
        let manifest_path =
            copilot_home_with_manifest(home, COPILOT_USER_MANIFEST);
        install(home, "/usr/local/bin/codebase-memory-mcp", false, false);
        assert_eq!(read(&manifest_path), COPILOT_USER_MANIFEST);
    });
}

// C: cli_copilot_uninstall_preserves_foreign_named_manifest
#[test]
fn copilot_uninstall_keeps_a_user_manifest_of_our_name() {
    isolated(&[], |home| {
        let manifest_path =
            copilot_home_with_manifest(home, COPILOT_USER_MANIFEST);
        assert_ok(&uninstall(home, &installed_binary(home), false));
        assert_eq!(read(&manifest_path), COPILOT_USER_MANIFEST);
    });
}

// C: cli_copilot_uninstall_preserves_canonical_shaped_foreign_manifest
#[test]
fn copilot_uninstall_keeps_a_manifest_made_for_another_binary() {
    isolated(&[], |home| {
        let foreign = "{\"version\":1,\"hooks\":{\
             \"sessionStart\":[{\"type\":\"command\",\
             \"bash\":\"/opt/foreign/cbm hook-augment --event SessionStart \
             --dialect copilot\",\
             \"powershell\":\"& /opt/foreign/cbm hook-augment --event \
             SessionStart --dialect copilot\",\"timeoutSec\":5}],\
             \"subagentStart\":[{\"type\":\"command\",\
             \"bash\":\"/opt/foreign/cbm hook-augment --event SubagentStart \
             --dialect copilot\",\
             \"powershell\":\"& /opt/foreign/cbm hook-augment --event \
             SubagentStart --dialect copilot\",\"timeoutSec\":5}]}}\n";
        let manifest_path = copilot_home_with_manifest(home, foreign);
        assert_ok(&uninstall(home, &installed_binary(home), false));
        assert_eq!(read(&manifest_path), foreign);
    });
}

// C: cli_copilot_install_upgrades_previous_manifest
#[test]
fn copilot_pass_upgrades_and_removes_the_previous_manifest() {
    isolated(&[], |home| {
        let binary = installed_binary(home);
        let previous = build_copilot_hook_manifest(&binary, false).unwrap();
        let current = build_copilot_hook_manifest(&binary, true).unwrap();
        let manifest_path = copilot_home_with_manifest(home, &previous);

        assert_ok(&install(home, &binary, false, false));
        assert_eq!(read(&manifest_path), current);
        assert_ok(&install(home, &binary, false, false));
        assert_eq!(read(&manifest_path), current);

        write(&manifest_path, &previous);
        assert_ok(&uninstall(home, &binary, false));
        assert!(!exists(&manifest_path));
    });
}

// C: cli_lifecycle_hooks_preserve_foreign_substring_commands
#[test]
fn qwen_and_factory_keep_user_commands_that_name_the_product() {
    isolated(&[], |home| {
        let qwen_settings = format!("{home}/.qwen/settings.json");
        let factory_hooks = format!("{home}/.factory/hooks.json");
        let binary = installed_binary(home);
        let qwen_foreign = "{\"hooks\":{\
             \"SessionStart\":[{\"matcher\":\"startup|resume|clear|compact\",\
             \"hooks\":[{\"type\":\"command\",\
             \"command\":\"/opt/user-codebase-memory-mcp-wrapper \
             --keep-session\"}]}],\
             \"SubagentStart\":[{\"matcher\":\"*\",\"hooks\":[{\
             \"type\":\"command\",\
             \"command\":\"/opt/user-codebase-memory-mcp-wrapper \
             --keep-subagent\"}]}]}}\n";
        let factory_foreign = "{\"hooks\":{\"SessionStart\":[{\"hooks\":[{\
             \"type\":\"command\",\
             \"command\":\"/opt/user-codebase-memory-mcp-wrapper \
             --keep-factory\"}]}]}}\n";
        write(&qwen_settings, qwen_foreign);
        write(&factory_hooks, factory_foreign);

        let install_pass = install(home, &binary, false, false);
        let qwen = read(&qwen_settings);
        assert!(
            contains_all(
                &qwen,
                &["--keep-session", "--keep-subagent", "hook-augment"]
            ),
            "{qwen}"
        );
        let factory = read(&factory_hooks);
        // Factory hooks are withheld on Windows.
        if cfg!(windows) {
            assert_eq!(factory, factory_foreign);
        } else {
            assert!(
                contains_all(&factory, &["--keep-factory", "hook-augment"]),
                "{factory}"
            );
        }

        let uninstall_pass = uninstall(home, &binary, false);
        let qwen = read(&qwen_settings);
        assert!(
            contains_all(&qwen, &["--keep-session", "--keep-subagent"]),
            "{qwen}"
        );
        assert!(!qwen.contains("hook-augment"), "{qwen}");
        let factory = read(&factory_hooks);
        if cfg!(windows) {
            assert_eq!(factory, factory_foreign);
        } else {
            assert!(factory.contains("--keep-factory"), "{factory}");
            assert!(!factory.contains("hook-augment"), "{factory}");
        }
        assert_ok(&install_pass);
        assert_ok(&uninstall_pass);
    });
}
