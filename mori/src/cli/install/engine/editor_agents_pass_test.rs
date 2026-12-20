//! Whole install and uninstall passes over the editor agents, converted
//! from the C suite. Each test names its C original.

use crate::client_config::{AgentEdit, install_editor_mcp, install_vscode_mcp};
use crate::clients::detect_agents;
use crate::install::engine::sandbox::{
    install, install_with, isolated, plan_json, read, uninstall, write,
};
use std::path::Path;

const BIN: &str = "/usr/local/bin/codebase-memory-mcp";
const OPT_BIN: &str = "/opt/codebase-memory-mcp";
const OWNED_SECTION: &str = "Codebase Knowledge Graph (codebase-memory-mcp)";
const XDG: (&str, &str) = ("XDG_CONFIG_HOME", "{home}/.config");

/// The path `mori uninstall` treats as the installed binary.
fn installed(home: &str) -> String {
    let leaf = if cfg!(windows) {
        "codebase-memory-mcp.exe"
    } else {
        "codebase-memory-mcp"
    };
    format!("{home}/.local/bin/{leaf}")
}

fn assert_has(text: &str, terms: &[&str]) {
    for term in terms {
        assert!(text.contains(term), "missing {term:?} in:\n{text}");
    }
}

fn assert_lacks(text: &str, terms: &[&str]) {
    for term in terms {
        assert!(!text.contains(term), "unexpected {term:?} in:\n{text}");
    }
}

fn is_symlink(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|state| state.is_symlink())
}

fn plan(home: &str, binary: &str) -> serde_json::Value {
    serde_json::from_str(&plan_json(home, binary).unwrap()).unwrap()
}

fn plan_lists(plan: &serde_json::Value, key: &str, path: &str) -> bool {
    plan[key]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item == path))
}

fn plan_has_hook_for(plan: &serde_json::Value, agent: &str) -> bool {
    plan["hooks_planned"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["agent"] == agent))
}

// C: cli_uninstall_removes_binary_and_index_when_agent_config_cleanup_fails
// The agent half only: the binary and index removal belong to the command.
#[cfg(unix)]
#[test]
fn uninstall_reports_a_dangling_cursor_config_link_and_leaves_it() {
    isolated(&[], |home| {
        let config = format!("{home}/.cursor/mcp.json");
        std::fs::create_dir_all(format!("{home}/.cursor")).unwrap();
        std::os::unix::fs::symlink(
            format!("{home}/.dotfiles/cursor/mcp.json"),
            &config,
        )
        .unwrap();

        let pass = uninstall(home, &installed(home), false);
        assert!(!pass.ok, "{}{}", pass.out, pass.err);
        assert!(pass.errors > 0);
        assert!(pass.err.contains(&config), "{}", pass.err);
        assert!(is_symlink(&config));
    });
}

// C: cli_uninstall_cleans_user_owned_symlinked_config
// The agent half only: the binary and index removal belong to the command.
#[cfg(unix)]
#[test]
fn uninstall_cleans_a_cursor_config_through_a_user_owned_link() {
    isolated(&[], |home| {
        let binary = installed(home);
        let config = format!("{home}/.cursor/mcp.json");
        let dotfiles_config = format!("{home}/.dotfiles/cursor/mcp.json");
        std::fs::create_dir_all(format!("{home}/.cursor")).unwrap();
        write(
            &dotfiles_config,
            "{\n  \"mcpServers\": {\n    \"keep\": {\"command\": \"x\"}\n  \
             }\n}\n",
        );
        assert!(install_editor_mcp(&binary, &dotfiles_config) == AgentEdit::Ok);
        std::os::unix::fs::symlink(&dotfiles_config, &config).unwrap();

        let pass = uninstall(home, &binary, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert!(is_symlink(&config));
        assert_eq!(
            std::fs::read_link(&config).unwrap(),
            Path::new(&dotfiles_config)
        );
        let after = read(&dotfiles_config);
        assert_has(&after, &["\"keep\""]);
        assert_lacks(&after, &["codebase-memory-mcp"]);
        assert_lacks(&pass.err, &["error:"]);
    });
}

// C: cli_openclaw_compaction_preserves_user_owned_section
// The C check that CBM_CACHE_DIR is restored tests the C command's own
// environment handling and is not carried over.
#[test]
fn openclaw_uninstall_removes_only_its_own_compaction_section() {
    isolated(&[], |home| {
        let config = format!("{home}/.openclaw/openclaw.json");
        write(
            &config,
            "{\"agents\":{\"defaults\":{\"compaction\":{\
             \"postCompactionSections\":[\"Codebase Memory\",\
             \"User Notes\"]}}}}\n",
        );

        install(home, BIN, false, false);
        assert_has(
            &read(&config),
            &[OWNED_SECTION, "Codebase Memory", "User Notes"],
        );

        let pass = uninstall(home, &installed(home), false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        let after = read(&config);
        assert_has(&after, &["Codebase Memory", "User Notes"]);
        assert_lacks(&after, &[OWNED_SECTION]);
    });
}

// C: cli_openclaw_profile_uses_profile_state_and_default_workspace
#[test]
fn openclaw_profile_keeps_state_apart_and_workspace_under_the_default() {
    isolated(&[("OPENCLAW_PROFILE", "work")], |home| {
        write(&format!("{home}/.openclaw-work/openclaw.json"), "{}\n");

        assert!(detect_agents(home).openclaw);
        let plan = plan_json(home, BIN).unwrap();
        assert_has(
            &plan,
            &[
                "/.openclaw-work/openclaw.json",
                "/.openclaw/workspace-work/AGENTS.md",
            ],
        );
        assert_lacks(&plan, &["/.openclaw-work/workspace-work/AGENTS.md"]);
    });
}

// C: cli_openclaw_uninstall_removes_compaction_when_workspace_is_ambiguous
#[test]
fn openclaw_uninstall_removes_compaction_without_a_resolved_workspace() {
    isolated(&[], |home| {
        let config = format!("{home}/.openclaw/openclaw.json");
        write(
            &config,
            "{\"$include\":[\"one.json\",\"two.json\"],\"agents\":{\
             \"defaults\":{\
             \"compaction\":{\"postCompactionSections\":[\
             \"Codebase Knowledge Graph (codebase-memory-mcp)\"]}}}}\n",
        );

        let pass = uninstall(home, &installed(home), false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        let after = read(&config);
        assert!(!after.is_empty());
        assert_lacks(&after, &[OWNED_SECTION]);
    });
}

// C: cli_vscode_profile_mcp_uninstall
// The last block is not in the C test: it runs the install pass over the
// same base and profile files, the half the engine-level test cannot reach.
#[test]
fn vscode_passes_reach_the_base_config_and_every_profile() {
    isolated(&[XDG], |home| {
        let binary = installed(home);
        let user = if cfg!(target_os = "macos") {
            format!("{home}/Library/Application Support/Code/User")
        } else if cfg!(windows) {
            format!("{home}/AppData/Roaming/Code/User")
        } else {
            format!("{home}/.config/Code/User")
        };
        let base = format!("{user}/mcp.json");
        let profile = format!("{user}/profiles/profile-one/mcp.json");
        std::fs::create_dir_all(format!("{user}/profiles/profile-one")).unwrap();
        assert!(install_vscode_mcp(&binary, &base) == AgentEdit::Ok);
        assert!(install_vscode_mcp(&binary, &profile) == AgentEdit::Ok);

        let pass = uninstall(home, &binary, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        for path in [&base, &profile] {
            let after = read(path);
            assert!(!after.is_empty(), "{path}");
            assert_lacks(&after, &["codebase-memory-mcp"]);
        }

        let pass = install(home, &binary, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert_has(&read(&base), &[&binary]);
        assert_has(&read(&profile), &[&binary]);
    });
}

// C: cli_install_agent_config_symlinks_issue2671
#[cfg(unix)]
#[test]
fn zed_config_directory_link_is_followed_only_to_a_user_owned_directory() {
    use std::os::unix::fs::{MetadataExt, chown, symlink};
    isolated(&[XDG], |home| {
        let dotfiles_zed = format!("{home}/dotfiles/zed");
        let settings = format!("{dotfiles_zed}/settings.json");
        write(&settings, "{\"theme\": \"Ayu Dark\"}\n");
        let parent = if cfg!(target_os = "macos") {
            format!("{home}/Library/Application Support")
        } else {
            format!("{home}/.config")
        };
        std::fs::create_dir_all(&parent).unwrap();
        let leaf = if cfg!(target_os = "macos") {
            "Zed"
        } else {
            "zed"
        };
        let link = format!("{parent}/{leaf}");

        // A dangling link and a link to a regular file are not a Zed home.
        symlink(format!("{home}/dotfiles/missing-zed"), &link).unwrap();
        assert!(!detect_agents(home).zed);
        std::fs::remove_file(&link).unwrap();

        symlink(&settings, &link).unwrap();
        assert!(!detect_agents(home).zed);
        std::fs::remove_file(&link).unwrap();

        // A directory another user owns is refused. Root owns `/` itself,
        // so root needs a directory handed to another user.
        let mut unowned = "/".to_owned();
        if std::fs::metadata(home).unwrap().uid() == 0 {
            unowned = format!("{home}/dotfiles/foreign-zed");
            std::fs::create_dir_all(&unowned).unwrap();
            chown(&unowned, Some(65534), Some(65534)).unwrap();
        }
        symlink(&unowned, &link).unwrap();
        assert!(!detect_agents(home).zed);
        std::fs::remove_file(&link).unwrap();

        symlink(&dotfiles_zed, &link).unwrap();
        let pass = install_with(home, BIN, false, false, Some("zed"), true);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert_has(&read(&settings), &["codebase-memory-mcp", "Ayu Dark"]);
        assert!(is_symlink(&link));
    });
}

// C: cli_install_agent_config_file_symlink_issue2671
#[cfg(unix)]
#[test]
fn zed_settings_file_link_is_written_through_and_stays_a_link() {
    isolated(&[XDG], |home| {
        let settings = format!("{home}/dotfiles/zed/settings.json");
        write(&settings, "{\"theme\": \"Ayu Dark\"}\n");
        let (zed_dir, target) = if cfg!(target_os = "macos") {
            (
                format!("{home}/Library/Application Support/Zed"),
                "../../../dotfiles/zed/settings.json",
            )
        } else {
            (
                format!("{home}/.config/zed"),
                "../../dotfiles/zed/settings.json",
            )
        };
        std::fs::create_dir_all(&zed_dir).unwrap();
        let link = format!("{zed_dir}/settings.json");
        std::os::unix::fs::symlink(target, &link).unwrap();

        let pass = install_with(home, BIN, false, false, Some("zed"), true);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert_has(&read(&settings), &["codebase-memory-mcp", "Ayu Dark"]);
        assert!(is_symlink(&link));
    });
}

const MALFORMED: &str = "{ invalid config\n";

// C: cli_agent_install_reports_safe_editor_refusal
#[test]
fn install_fails_and_keeps_a_malformed_openclaw_config() {
    isolated(&[], |home| {
        let config = format!("{home}/.openclaw/openclaw.json");
        write(&config, MALFORMED);

        let pass = install(home, BIN, false, false);
        assert!(!pass.ok, "{}{}", pass.out, pass.err);
        assert_eq!(read(&config), MALFORMED);
    });
}

// C: cli_agent_uninstall_reports_safe_editor_refusal
// The agent half only: removing the binary and the activation lease counts
// belong to the command.
#[test]
fn uninstall_fails_and_keeps_a_malformed_openclaw_config() {
    isolated(&[], |home| {
        let config = format!("{home}/.openclaw/openclaw.json");
        write(&config, MALFORMED);

        let pass = uninstall(home, &installed(home), false);
        assert!(!pass.ok, "{}{}", pass.out, pass.err);
        assert!(pass.errors > 0);
        assert_eq!(read(&config), MALFORMED);
    });
}

// C: cli_junie_current_durable_context_contract
#[test]
fn junie_gets_a_read_only_graph_subagent_and_keeps_user_owned_files() {
    isolated(&[], |home| {
        let skill = format!("{home}/.junie/skills/codebase-memory/SKILL.md");
        let agent = format!("{home}/.junie/agents/codebase-memory.md");
        let settings = format!("{home}/.junie/settings.json");
        std::fs::create_dir_all(format!("{home}/.junie")).unwrap();

        let receipt = plan(home, OPT_BIN);
        assert!(plan_lists(&receipt, "skill_files_planned", &skill));
        assert!(plan_lists(&receipt, "agent_files_planned", &agent));
        assert!(!plan_has_hook_for(&receipt, "Junie"));
        assert!(!plan_has_hook_for(&receipt, "Junie CLI"));

        let pass = install(home, OPT_BIN, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        let skill_once = read(&skill);
        let agent_once = read(&agent);
        assert_has(
            &skill_once,
            &["name: codebase-memory", "search_graph", "trace_path"],
        );
        assert_has(
            &agent_once,
            &[
                "name: \"codebase-memory\"",
                "description:",
                "tools: [\"Read\", \"Grep\", \"Glob\"]",
                "mcpServers: [\"codebase-memory-analysis\"]",
                "Tier 2",
                "check_index_coverage",
            ],
        );
        assert_lacks(
            &agent_once,
            &[
                "Bash",
                "Edit",
                "Write",
                "hooks:",
                "permission",
                "allowlist",
                "@mcp",
            ],
        );
        assert_eq!(agent_once.matches("mcpServers").count(), 1);
        assert!(!Path::new(&settings).exists());

        let pass = install(home, OPT_BIN, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert_eq!(read(&agent), agent_once);
        assert_eq!(read(&skill), skill_once);

        let pass = uninstall(home, &installed(home), false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert!(!Path::new(&skill).exists());
        assert!(!Path::new(&agent).exists());

        let user_skill =
            "---\nname: codebase-memory\n---\nUser-owned Junie skill.\n";
        let user_agent = "---\nname: \"codebase-memory\"\n\
                          description: User-owned Junie agent.\n---\n";
        let pass = install(home, OPT_BIN, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        write(&skill, user_skill);
        write(&agent, user_agent);
        let pass = uninstall(home, &installed(home), false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert_eq!(read(&skill), user_skill);
        assert_eq!(read(&agent), user_agent);
    });
}

// C: cli_openclaw_resolves_active_json5_workspace
#[test]
fn openclaw_instructions_follow_the_json5_default_workspace() {
    isolated(&[], |home| {
        write(
            &format!("{home}/.openclaw/openclaw.json"),
            "{ agents: { defaults: { workspace: '~/active claw', }, }, }\n",
        );

        install(home, BIN, false, false);
        assert!(Path::new(&format!("{home}/active claw/AGENTS.md")).exists());
        assert!(
            !Path::new(&format!("{home}/.openclaw/workspace/AGENTS.md"))
                .exists()
        );
    });
}

// C: cli_kiro_and_hermes_homes_are_honored
#[test]
fn kiro_and_hermes_home_variables_set_detection_and_planned_paths() {
    let envs = [
        ("KIRO_HOME", "{home}/custom-kiro"),
        ("HERMES_HOME", "{home}/custom-hermes"),
    ];
    isolated(&envs, |home| {
        let kiro_home = format!("{home}/custom-kiro");
        let hermes_home = format!("{home}/custom-hermes");
        std::fs::create_dir_all(&kiro_home).unwrap();
        std::fs::create_dir_all(&hermes_home).unwrap();

        let agents = detect_agents(home);
        assert!(agents.kiro);
        assert!(agents.hermes);
        assert_has(
            &plan_json(home, BIN).unwrap(),
            &[
                &kiro_home,
                "/steering/codebase-memory.md",
                &hermes_home,
                "/skills/codebase-memory/SKILL.md",
            ],
        );
    });
}

// C: cli_relative_kiro_and_hermes_homes_never_target_root
// The Windows Hermes path is a line-for-line port and has not been run.
#[test]
fn relative_kiro_and_hermes_homes_fall_back_under_the_home() {
    let envs = [
        ("KIRO_HOME", "relative-kiro"),
        ("HERMES_HOME", "relative-hermes"),
    ];
    isolated(&envs, |home| {
        for name in ["kiro", "hermes"] {
            let program = format!("{home}/bin/{name}");
            write(&program, "#!/bin/sh\nexit 0\n");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::Permissions::from_mode(0o755);
                std::fs::set_permissions(&program, mode).unwrap();
            }
        }

        let hermes = if cfg!(windows) {
            format!("{home}/AppData/Local/hermes/config.yaml")
        } else {
            format!("{home}/.hermes/config.yaml")
        };
        let plan = plan_json(home, BIN).unwrap();
        assert_has(
            &plan,
            &[&format!("{home}/.kiro/settings/mcp.json"), &hermes],
        );
        assert_lacks(&plan, &["\"/settings/mcp.json\"", "\"/config.yaml\""]);
    });
}

// C: cli_windsurf_rules_refuse_to_exceed_official_limit
#[test]
fn windsurf_rules_near_the_size_limit_are_left_alone_and_install_fails() {
    isolated(&[], |home| {
        let rules = format!("{home}/.codeium/windsurf/memories/global_rules.md");
        // Windsurf caps the file at 6,000 characters; this leaves too little
        // room for the managed block.
        let original = "u".repeat(5900);
        write(&rules, &original);

        let pass = install(home, BIN, false, false);
        assert!(!pass.ok, "{}{}", pass.out, pass.err);
        assert_eq!(read(&rules), original);
    });
}

// C: cli_read_only_agents_do_not_receive_mutating_mcp_server
#[test]
fn qoder_junie_and_kiro_graph_agents_stay_least_privilege() {
    isolated(&[], |home| {
        for dir in [".qoder", ".junie", ".kiro"] {
            std::fs::create_dir_all(format!("{home}/{dir}")).unwrap();
        }

        let pass = install(home, OPT_BIN, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);

        let qoder = read(&format!("{home}/.qoder/agents/codebase-memory.md"));
        assert_has(
            &qoder,
            &[
                "mcpServers:",
                "- mori-graph",
                "mcp__mori-graph__search_graph",
                "check_index_coverage",
            ],
        );
        assert_lacks(&qoder, &["Bash", "Write", "Edit"]);

        let junie = read(&format!("{home}/.junie/agents/codebase-memory.md"));
        assert_has(
            &junie,
            &[
                "mcpServers: [\"codebase-memory-analysis\"]",
                "hard-enforces the analysis tool profile",
                "tools: [\"Read\", \"Grep\", \"Glob\"]",
                "check_index_coverage",
            ],
        );
        assert_lacks(&junie, &["Bash", "Write", "Edit"]);

        let kiro = read(&format!("{home}/.kiro/agents/codebase-memory.json"));
        assert_has(
            &kiro,
            &[
                "\"mcpServers\"",
                "\"includeMcpJson\": false",
                "@mori-graph/search_graph",
                "--tool-profile",
                "analysis",
                "check_index_coverage",
            ],
        );
        assert_lacks(
            &kiro,
            &[
                "\"@mori-graph\"",
                "delete_project",
                "manage_adr",
                "index_repository",
                "ingest_traces",
            ],
        );
    });
}

// C: cli_junie_foreign_analysis_alias_falls_back_to_parent_handoff
#[test]
fn junie_foreign_analysis_alias_is_kept_and_forces_parent_handoff() {
    isolated(&[], |home| {
        let config = format!("{home}/.junie/mcp/mcp.json");
        let foreign = "{\"mcpServers\":{\"codebase-memory-analysis\":{\
                       \"command\":\"/opt/user-tool\",\
                       \"args\":[\"--private\"]}},\
                       \"theme\":\"dark\"}\n";
        write(&config, foreign);

        let pass = install(home, OPT_BIN, false, false);
        assert!(!pass.ok, "{}{}", pass.out, pass.err);
        assert_eq!(read(&config), foreign);
        let agent = read(&format!("{home}/.junie/agents/codebase-memory.md"));
        assert_has(&agent, &["parent agent must supply", "coverage evidence"]);
        assert_lacks(&agent, &["mcpServers", "codebase-memory-analysis"]);
    });
}

// C: cli_detect_agents_finds_modern_kilo
#[test]
fn modern_kilo_home_is_detected_and_planned_at_kilo_jsonc() {
    isolated(&[], |home| {
        std::fs::create_dir_all(format!("{home}/.config/kilo")).unwrap();

        assert!(detect_agents(home).kilocode);
        let plan = plan_json(home, BIN).unwrap();
        assert_has(&plan, &["/.config/kilo/kilo.jsonc"]);
        assert_lacks(&plan, &["kilocode.kilo-code/settings/mcp_settings.json"]);
    });
}
