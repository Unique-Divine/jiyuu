use super::*;
use AgentClientId::*;
use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture {
    dir: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mori-agent-client-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self { dir }
    }

    fn file(&self, content: &str) -> String {
        let path = self.dir.join("config");
        fs::write(&path, content).unwrap();
        path.to_str().unwrap().to_owned()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn options<'a>() -> ResolveOptions<'a> {
    ResolveOptions {
        home_dir: "/home/tester".as_ref(),
        path_exists: Some(&|_| false),
        command_exists: Some(&|_| false),
        ..Default::default()
    }
}

fn resolve(id: AgentClientId, options: &ResolveOptions<'_>) -> String {
    agent_client_resolve_path(id, options).unwrap().unwrap()
}

#[test]
fn agent_clients_resolve_documented_paths_and_precedence() {
    let mut o = options();
    assert_eq!(resolve(Qoder, &o), "/home/tester/.qoder/settings.json");
    assert_eq!(resolve(Kimi, &o), "/home/tester/.kimi-code/mcp.json");
    assert_eq!(resolve(GitlabDuo, &o), "/home/tester/.gitlab/duo/mcp.json");
    o.kimi_code_home = Some("/opt/kimi home".as_ref());
    o.glab_config_dir = Some("/opt/gitlab".as_ref());
    o.xdg_config_home = Some("/xdg".as_ref());
    assert_eq!(resolve(Kimi, &o), "/opt/kimi home/mcp.json");
    assert_eq!(resolve(GitlabDuo, &o), "/opt/gitlab/duo/mcp.json");
    o.glab_config_dir = None;
    assert_eq!(resolve(GitlabDuo, &o), "/xdg/gitlab/duo/mcp.json");
    assert_eq!(
        resolve(Amp, &o),
        "/home/tester/.config/agents/skills/codebase-memory/mcp.json"
    );
    assert_eq!(resolve(Devin, &o), "/home/tester/.config/devin/config.json");
    o.is_windows = true;
    o.appdata_dir = Some("/roaming".as_ref());
    assert_eq!(resolve(Devin, &o), "/roaming/devin/config.json");
}

#[test]
fn agent_clients_next_wave_metadata_matches_supported_surfaces() {
    assert_eq!(
        agent_client_by_id(Continue).stability,
        AgentStability::Conditional
    );
    assert_eq!(
        agent_client_by_id(VisualStudio).stability,
        AgentStability::Conditional
    );
    assert_eq!(
        agent_client_by_id(RovoDev).capabilities & (CAP_SKILL | CAP_AGENT),
        CAP_SKILL | CAP_AGENT
    );
    assert_eq!(
        agent_client_by_id(GitlabDuo).capabilities & CAP_HOOK,
        CAP_HOOK
    );
    assert_eq!(agent_client_by_id(Devin).capabilities & CAP_AGENT, 0);
    assert_eq!(
        agent_client_by_id(RooCode).stability,
        AgentStability::Conditional
    );
    assert_eq!(
        agent_client_by_id(AmazonQ).display_name,
        "Amazon Q Developer IDE"
    );
    assert_eq!(
        agent_client_by_id(Codebuddy).display_name,
        "CodeBuddy Code CLI"
    );
    assert_eq!(
        agent_client_by_id(Codebuddy).detection_command,
        Some("codebuddy")
    );
    assert_eq!(agent_client_by_id(IbmBobIde).display_name, "IBM Bob IDE");
    assert_eq!(agent_client_by_id(IbmBobIde).detection_command, None);
    assert_eq!(
        agent_client_by_id(IbmBobShell).detection_command,
        Some("bob")
    );
    assert_eq!(agent_client_by_id(Pochi).detection_command, Some("pochi"));
    assert_eq!(
        agent_client_by_id(SourcegraphCody).stability,
        AgentStability::OptIn
    );
    assert_eq!(agent_client_by_id(SourcegraphCody).capabilities, CAP_MCP);
}

#[test]
fn agent_clients_rovo_compatibility_prefers_existing_documented_filename() {
    let paths = RefCell::new(vec!["/home/tester/.rovodev/mcp_config.json"]);
    let probe = |path: &std::ffi::OsStr| {
        path.to_str()
            .is_some_and(|path| paths.borrow().contains(&path))
    };
    let o = ResolveOptions {
        path_exists: Some(&probe),
        ..options()
    };
    assert_eq!(
        resolve(RovoDev, &o),
        "/home/tester/.rovodev/mcp_config.json"
    );
    paths.borrow_mut().push("/home/tester/.rovodev/mcp.json");
    assert_eq!(resolve(RovoDev, &o), "/home/tester/.rovodev/mcp.json");
}

#[test]
fn agent_clients_resolve_rovo_override_and_conditional_paths() {
    let fixture = Fixture::new();
    let home = fixture.dir.to_str().unwrap().replace('\\', "/");
    fs::create_dir(fixture.dir.join(".rovodev")).unwrap();
    let config = format!("{home}/.rovodev/config.yml");
    let safe = format!("{home}/.rovodev/custom/rovo mcp.json");
    fs::write(&config, format!("mcp:\n  mcpConfigPath: \"{safe}\"\n")).unwrap();
    let paths = RefCell::new(vec![config.as_str()]);
    let probe = |value: &std::ffi::OsStr| {
        value
            .to_str()
            .is_some_and(|value| paths.borrow().contains(&value))
    };
    let mut o = ResolveOptions {
        home_dir: home.as_ref(),
        is_windows: cfg!(windows),
        path_exists: Some(&probe),
        ..Default::default()
    };
    assert_eq!(resolve(RovoDev, &o), safe);
    let mut raw = b"# comment: \xff\n".to_vec();
    raw.extend_from_slice(
        format!("mcp:\n  mcpConfigPath: \"{safe}\"\n").as_bytes(),
    );
    fs::write(&config, raw).unwrap();
    assert_eq!(resolve(RovoDev, &o), safe);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        fs::write(
            &config,
            b"mcp:\n  mcpConfigPath: ~/.rovodev/mcp-\xff.json\n",
        )
        .unwrap();
        let raw = agent_client_resolve_path_native(RovoDev, &o)
            .unwrap()
            .unwrap();
        assert_eq!(
            raw.as_bytes(),
            [home.as_bytes(), b"/.rovodev/mcp-\xff.json"].concat()
        );
        fs::write(&config, format!("mcp:\n  mcpConfigPath: \"{safe}\"\n"))
            .unwrap();
    }
    assert_eq!(agent_client_resolve_path(Continue, &o), Ok(None));
    o.continue_config_path = Some(config.as_ref());
    assert_eq!(resolve(Continue, &o), config);
    assert_eq!(agent_client_resolve_path(Trae, &o), Ok(None));
    o.trae_config_path = Some("/missing/trae.json".as_ref());
    assert_eq!(agent_client_resolve_path(Trae, &o), Ok(None));
    paths.borrow_mut().push("/missing/trae.json");
    assert_eq!(resolve(Trae, &o), "/missing/trae.json");
}

#[test]
fn agent_clients_rovo_override_rejects_relative_and_traversal_paths() {
    let fixture = Fixture::new();
    let home = fixture.dir.to_str().unwrap().replace('\\', "/");
    fs::create_dir(fixture.dir.join(".rovodev")).unwrap();
    let config = format!("{home}/.rovodev/config.yml");
    let o = ResolveOptions {
        home_dir: home.as_ref(),
        is_windows: cfg!(windows),
        ..Default::default()
    };
    for value in ["mcp.json", "../outside.json", "~/.rovodev/../outside.json"] {
        fs::write(&config, format!("mcp:\n  mcpConfigPath: \"{value}\"\n"))
            .unwrap();
        assert_eq!(agent_client_resolve_path(RovoDev, &o), Err(ResolveError));
    }
}

#[test]
fn agent_clients_rovo_override_rejects_absolute_paths_outside_user_root() {
    let fixture = Fixture::new();
    let home = fixture.dir.to_str().unwrap().replace('\\', "/");
    fs::create_dir(fixture.dir.join(".rovodev")).unwrap();
    let config = format!("{home}/.rovodev/config.yml");
    let o = ResolveOptions {
        home_dir: home.as_ref(),
        is_windows: cfg!(windows),
        ..Default::default()
    };
    for value in [
        format!("{home}/outside.json"),
        format!("{home}/.rovodev-shadow/mcp.json"),
        format!("{home}/.rovodev/nested/../../outside.json"),
    ] {
        fs::write(&config, format!("mcp:\n  mcpConfigPath: \"{value}\"\n"))
            .unwrap();
        assert_eq!(agent_client_resolve_path(RovoDev, &o), Err(ResolveError));
    }
}

#[test]
fn agent_clients_detection_avoids_generic_binary_false_positives() {
    let o = ResolveOptions {
        command_exists: Some(&|name| {
            ["glab", "code", "cody", "bob"].contains(&name)
        }),
        ..options()
    };
    assert!(!agent_client_detect(GitlabDuo, &o));
    assert!(!agent_client_detect(RooCode, &o));
    assert!(!agent_client_detect(SourcegraphCody, &o));
    assert!(!agent_client_detect(IbmBobIde, &o));
    assert!(agent_client_detect(IbmBobShell, &o));
}

#[test]
fn agent_clients_detect_installed_client_directories_before_mcp_exists() {
    for (id, path) in [
        (Qoder, "/home/tester/.qoder"),
        (Kimi, "/home/tester/.kimi-code"),
        (GitlabDuo, "/home/tester/.gitlab/duo"),
        (RovoDev, "/home/tester/.rovodev"),
        (Amp, "/home/tester/.config/amp"),
        (Devin, "/home/tester/.config/devin"),
        (Tabnine, "/home/tester/.tabnine"),
        (AmazonQ, "/home/tester/.aws/amazonq"),
        (Pi, "/home/tester/.pi/agent"),
    ] {
        assert!(!agent_client_detect(id, &options()));
        let probe = |value: &std::ffi::OsStr| value == path;
        let o = ResolveOptions {
            path_exists: Some(&probe),
            ..options()
        };
        assert!(agent_client_detect(id, &o));
    }
    for (id, path, o) in [
        (
            Kimi,
            "/opt/kimi-code-home",
            ResolveOptions {
                kimi_code_home: Some("/opt/kimi-code-home".as_ref()),
                ..options()
            },
        ),
        (
            GitlabDuo,
            "/opt/gitlab/duo",
            ResolveOptions {
                glab_config_dir: Some("/opt/gitlab".as_ref()),
                ..options()
            },
        ),
        (
            Devin,
            "/home/tester/.config/devin",
            ResolveOptions {
                xdg_config_home: Some("/xdg".as_ref()),
                ..options()
            },
        ),
    ] {
        assert!(!agent_client_detect(id, &o));
        let probe = |value: &std::ffi::OsStr| value == path;
        let o = ResolveOptions {
            path_exists: Some(&probe),
            ..o
        };
        assert!(agent_client_detect(id, &o));
    }
}

#[test]
fn agent_clients_marker_detection_remains_fail_closed_for_conditional_clients() {
    let o = ResolveOptions {
        path_exists: Some(&|_| true),
        ..options()
    };
    for id in [Trae, RooCode, SourcegraphCody, VisualStudio] {
        assert!(!agent_client_detect(id, &o));
    }
}

#[test]
fn agent_clients_amazon_q_prefers_current_then_existing_legacy_config() {
    let paths = RefCell::new(Vec::new());
    let probe = |value: &std::ffi::OsStr| {
        value
            .to_str()
            .is_some_and(|value| paths.borrow().contains(&value))
    };
    let o = ResolveOptions {
        path_exists: Some(&probe),
        ..options()
    };
    assert_eq!(
        resolve(AmazonQ, &o),
        "/home/tester/.aws/amazonq/default.json"
    );
    for path in [
        "/home/tester/.aws/amazonq/mcp.json",
        "/home/tester/.aws/amazonq/agents/default.json",
        "/home/tester/.aws/amazonq/default.json",
    ] {
        paths.borrow_mut().push(path);
        assert_eq!(resolve(AmazonQ, &o), path);
    }
}

#[test]
fn agent_clients_codebuddy_bob_and_pochi_use_documented_global_paths() {
    let paths = RefCell::new(Vec::new());
    let probe = |value: &std::ffi::OsStr| {
        value
            .to_str()
            .is_some_and(|value| paths.borrow().contains(&value))
    };
    let o = ResolveOptions {
        path_exists: Some(&probe),
        ..options()
    };
    assert_eq!(resolve(Codebuddy, &o), "/home/tester/.codebuddy/.mcp.json");
    for path in [
        "/home/tester/.codebuddy.json",
        "/home/tester/.codebuddy/mcp.json",
        "/home/tester/.codebuddy/.mcp.json",
    ] {
        paths.borrow_mut().push(path);
        assert_eq!(resolve(Codebuddy, &o), path);
    }
    assert_eq!(resolve(IbmBobIde, &o), "/home/tester/.bob/mcp.json");
    assert_eq!(
        resolve(IbmBobShell, &o),
        "/home/tester/.bob/mcp_settings.json"
    );
    assert_eq!(resolve(Pochi, &o), "/home/tester/.pochi/config.jsonc");
}

#[test]
fn agent_clients_pi_has_no_mcp_path_or_mutation() {
    let fixture = Fixture::new();
    let original = "{\"keep\":true}\n";
    let path = fixture.file(original);
    let o = ResolveOptions {
        command_exists: Some(&|command| command == "pi"),
        ..options()
    };
    assert_eq!(agent_client_resolve_path(Pi, &o), Ok(None));
    assert!(agent_client_detect(Pi, &o));
    assert_eq!(
        agent_client_install_mcp(Pi, &path, "/usr/bin/cbm"),
        AgentEdit::NotApplicable
    );
    assert_eq!(fs::read_to_string(path).unwrap(), original);
}

#[test]
fn agent_clients_cody_is_opt_in_and_requires_explicit_existing_settings() {
    let path = "/home/tester/.config/Code/User/settings.json";
    let mut o = ResolveOptions {
        command_exists: Some(&|command| ["code", "cody"].contains(&command)),
        ..options()
    };
    assert_eq!(agent_client_resolve_path(SourcegraphCody, &o), Ok(None));
    assert!(!agent_client_detect(SourcegraphCody, &o));
    o.cody_config_path = Some(path.as_ref());
    assert!(!agent_client_detect(SourcegraphCody, &o));
    let probe = |value: &std::ffi::OsStr| value == path;
    o.path_exists = Some(&probe);
    assert_eq!(resolve(SourcegraphCody, &o), path);
    assert!(agent_client_detect(SourcegraphCody, &o));
}

#[test]
fn agent_clients_omp_resolves_to_injected_agent_dir_when_provided() {
    let mut o = options();
    assert_eq!(resolve(Omp, &o), "/home/tester/.omp/agent/mcp.json");
    o.omp_agent_dir = Some("/custom/agent".as_ref());
    assert_eq!(resolve(Omp, &o), "/custom/agent/mcp.json");
    assert_eq!(agent_client_by_id(Omp).capabilities & CAP_INSTRUCTIONS, 0);
}

#[test]
fn agent_clients_registry_callbacks_apply_the_selected_schema() {
    let fixture = Fixture::new();
    for id in [
        Qoder,
        Kimi,
        GitlabDuo,
        RovoDev,
        Amp,
        Devin,
        Tabnine,
        VisualStudio,
        Trae,
        RooCode,
        AmazonQ,
        Codebuddy,
        IbmBobIde,
        IbmBobShell,
        Pochi,
        SourcegraphCody,
        Omp,
        Agentty,
    ] {
        let path = fixture.file("{\"keep\":true}\n");
        let profile = agent_client_by_id(id);
        assert_eq!(
            profile.install_mcp.unwrap()(id, path.as_ref(), "/usr/bin/cbm"),
            AgentEdit::Ok
        );
        let installed = fs::read_to_string(&path).unwrap();
        assert!(installed.contains("\"keep\":true"));
        assert!(installed.contains("\"codebase-memory-mcp\""));
        assert!(installed.contains("/usr/bin/cbm"));
        assert_eq!(
            profile.install_mcp.unwrap()(id, path.as_ref(), "/usr/bin/cbm"),
            AgentEdit::Ok
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), installed);
        assert_eq!(
            profile.remove_mcp.unwrap()(id, path.as_ref(), "/usr/bin/other"),
            AgentEdit::Foreign
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), installed);
        assert_eq!(
            profile.remove_mcp.unwrap()(id, path.as_ref(), "/usr/bin/cbm"),
            AgentEdit::Ok
        );
        assert!(
            !fs::read_to_string(&path)
                .unwrap()
                .contains("codebase-memory-mcp")
        );
    }
}

#[test]
fn agent_clients_cody_uses_literal_dotted_key_without_feature_or_permission_edits()
 {
    let fixture = Fixture::new();
    let original = "{\n  // user policy\n  \"cody.enabled\": false,\n  \"cody.permissions\": {\"trusted\": false},\n  \"cody.experimental.agent\": false\n}\n";
    let path = fixture.file(original);
    assert_eq!(
        agent_client_install_mcp(SourcegraphCody, &path, "/usr/bin/cbm"),
        AgentEdit::Ok
    );
    let installed = fs::read_to_string(&path).unwrap();
    assert!(installed.contains("\"cody.mcpServers\""));
    assert!(!installed.contains("\"mcpServers\""));
    for expected in [
        "\"cody.enabled\": false",
        "\"cody.permissions\": {\"trusted\": false}",
        "\"cody.experimental.agent\": false",
    ] {
        assert_eq!(installed.matches(expected).count(), 1);
    }
    assert!(
        !installed.contains("alwaysAllow") && !installed.contains("autoApprove")
    );
    let foreign = "{\"cody.mcpServers\":{\"codebase-memory-mcp\":{\"command\":\"foreign\",\"args\":[]}},\"cody.enabled\":false}\n";
    fs::write(&path, foreign).unwrap();
    assert_eq!(
        agent_client_install_mcp(SourcegraphCody, &path, "/usr/bin/cbm"),
        AgentEdit::Foreign
    );
    assert_eq!(fs::read_to_string(path).unwrap(), foreign);
}

#[test]
fn agent_clients_json_schemas_are_exact_and_policy_neutral() {
    let fixture = Fixture::new();
    let binary = "/opt/Codebase Memory/bin/cbm\\\"special";
    for (id, required) in [
        (Qoder, "\"mcpServers\""),
        (Kimi, "\"mcpServers\""),
        (GitlabDuo, "\"type\": \"stdio\""),
        (RovoDev, "\"transport\": \"stdio\""),
        (Amp, "\"codebase-memory-mcp\""),
        (Devin, "\"mcpServers\""),
        (Tabnine, "\"mcpServers\""),
        (VisualStudio, "\"servers\""),
        (Trae, "\"mcpServers\""),
        (Codebuddy, "\"mcpServers\""),
        (IbmBobIde, "\"mcpServers\""),
        (IbmBobShell, "\"mcpServers\""),
        (Pochi, "\"mcp\""),
        (Omp, "\"type\": \"stdio\""),
    ] {
        let path = fixture.file("{\n  // user-owned\n  \"keep\": true,\n}\n");
        assert_eq!(agent_client_install_mcp(id, &path, binary), AgentEdit::Ok);
        let installed = fs::read_to_string(&path).unwrap();
        for required in [required, "\"command\"", "\"args\": []"] {
            assert!(installed.contains(required), "{id:?}: {required}");
        }
        for forbidden in [
            "approvedTools",
            "allowedTools",
            "enable_instructions",
            "autoApprove",
            "alwaysAllow",
            "allowlist",
            "permissions",
        ] {
            assert!(!installed.contains(forbidden));
        }
        assert_eq!(agent_client_install_mcp(id, &path, binary), AgentEdit::Ok);
        assert_eq!(fs::read_to_string(path).unwrap(), installed);
    }
}

#[test]
fn agent_clients_new_standard_json_profiles_preserve_foreign_entries() {
    let fixture = Fixture::new();
    for id in [Codebuddy, IbmBobIde, IbmBobShell, Pochi, Omp] {
        let section = if id == Pochi { "mcp" } else { "mcpServers" };
        let foreign = format!(
            "{{\"{section}\":{{\"codebase-memory-mcp\":{{\"command\":\"foreign\",\"args\":[]}}}}}}\n"
        );
        let path = fixture.file(&foreign);
        assert_eq!(
            agent_client_install_mcp(id, &path, "/usr/bin/cbm"),
            AgentEdit::Foreign
        );
        assert_eq!(fs::read_to_string(path).unwrap(), foreign);
    }
}

#[test]
fn agent_clients_remove_only_canonical_and_missing_is_noop() {
    let fixture = Fixture::new();
    let path = fixture.file("{\"keep\":true}\n");
    assert_eq!(
        agent_client_remove_mcp(GitlabDuo, &path, "/usr/bin/cbm"),
        AgentEdit::Ok
    );
    assert_eq!(
        agent_client_install_mcp(GitlabDuo, &path, "/usr/bin/cbm"),
        AgentEdit::Ok
    );
    assert_eq!(
        agent_client_remove_mcp(GitlabDuo, &path, "/usr/bin/cbm"),
        AgentEdit::Ok
    );
    let removed = fs::read_to_string(path).unwrap();
    assert!(removed.contains("\"keep\":true"));
    assert!(!removed.contains("codebase-memory-mcp"));
}

#[test]
fn agent_clients_deep_same_name_json_fails_closed_byte_identically() {
    let fixture = Fixture::new();
    let deep = [
        "{\"mcpServers\":".repeat(256),
        r#"{"codebase-memory-mcp":{"command":"foreign","args":[]}}"#.to_owned(),
        "}".repeat(256),
        "\n".to_owned(),
    ]
    .concat();
    let path = fixture.file(&deep);
    for edit in [agent_client_install_mcp, agent_client_remove_mcp] {
        assert_eq!(edit(Qoder, &path, "/usr/bin/cbm"), AgentEdit::Error);
        assert_eq!(fs::read_to_string(&path).unwrap(), deep);
    }
}

#[test]
fn agent_clients_continue_refuses_foreign_same_name_and_nonsequence_section() {
    let fixture = Fixture::new();
    for (document, expected) in [
        (
            "mcpServers:\n  - name: \"codebase-memory-mcp\"\n    command: foreign\n    args: []\n",
            AgentEdit::Foreign,
        ),
        ("mcpServers: []\nkeep: true\n", AgentEdit::Error),
    ] {
        let path = fixture.file(document);
        assert_eq!(
            agent_client_install_mcp(Continue, &path, "/usr/bin/cbm"),
            expected
        );
        assert_eq!(fs::read_to_string(path).unwrap(), document);
    }
}

#[test]
fn agent_clients_omp_profile_does_not_register_global_instructions_capability() {
    let profile = agent_client_by_id(Omp);
    assert_eq!(profile.capabilities & CAP_INSTRUCTIONS, 0);
    assert_eq!(
        profile.capabilities & (CAP_MCP | CAP_SKILL | CAP_AGENT),
        CAP_MCP | CAP_SKILL | CAP_AGENT
    );
}

#[test]
fn agent_clients_refuse_foreign_and_preserve_modified_entries() {
    let fixture = Fixture::new();
    let foreign = "{\"mcpServers\":{\"codebase-memory-mcp\":{\"command\":\"foreign\",\"args\":[]}}}\n";
    let path = fixture.file(foreign);
    assert_eq!(
        agent_client_install_mcp(Qoder, &path, "/usr/bin/cbm"),
        AgentEdit::Foreign
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), foreign);
    let escaped = "{mcpServers:{\"codebase\\u002dmemory-mcp\":{command:'foreign',args:[]}}}\n";
    fs::write(&path, escaped).unwrap();
    assert_eq!(
        agent_client_install_mcp(Qoder, &path, "/usr/bin/cbm"),
        AgentEdit::Foreign
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), escaped);
    fs::write(&path, "{}\n").unwrap();
    assert_eq!(
        agent_client_install_mcp(Qoder, &path, "/usr/bin/cbm"),
        AgentEdit::Ok
    );
    let edited = fs::read_to_string(&path)
        .unwrap()
        .replace("/usr/bin/cbm", "Xusr/bin/cbm");
    fs::write(&path, &edited).unwrap();
    assert_eq!(
        agent_client_remove_mcp(Qoder, &path, "/usr/bin/cbm"),
        AgentEdit::Foreign
    );
    assert_eq!(fs::read_to_string(path).unwrap(), edited);
}

#[test]
fn agent_clients_malformed_json_fails_byte_identically() {
    let fixture = Fixture::new();
    let malformed = "{\"mcpServers\": [}\n";
    let path = fixture.file(malformed);
    assert_eq!(
        agent_client_install_mcp(Tabnine, &path, "/usr/bin/cbm"),
        AgentEdit::Error
    );
    assert_eq!(fs::read_to_string(path).unwrap(), malformed);
}

#[test]
fn agent_clients_continue_uses_owned_yaml_sequence_item() {
    let fixture = Fixture::new();
    let initial =
        "name: Local\nmcpServers:\n  - name: other\n    command: other\n";
    let path = fixture.file(initial);
    let binary = "/opt/cbm path/#quoted";
    assert_eq!(
        agent_client_install_mcp(Continue, &path, binary),
        AgentEdit::Ok
    );
    let first = fs::read_to_string(&path).unwrap();
    assert!(first.contains("  - name: codebase-memory-mcp\n"));
    assert!(first.contains("    command: \"/opt/cbm path/#quoted\"\n"));
    assert!(first.contains("  - name: other\n"));
    assert_eq!(first.matches("name: codebase-memory-mcp").count(), 1);
    assert_eq!(
        agent_client_install_mcp(Continue, &path, binary),
        AgentEdit::Ok
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), first);
    assert_eq!(
        agent_client_remove_mcp(Continue, &path, binary),
        AgentEdit::Ok
    );
    assert_eq!(fs::read_to_string(path).unwrap(), initial);
}

#[test]
fn cli_detect_agents_finds_agentty() {
    let profile = agent_client_by_stable_id("agentty").unwrap();
    assert_eq!(profile.id, Agentty);
    let fixture = Fixture::new();
    fs::create_dir(fixture.dir.join(".agentty")).unwrap();
    let o = ResolveOptions {
        home_dir: fixture.dir.as_os_str(),
        ..Default::default()
    };
    assert!(agent_client_detect(Agentty, &o));
    assert_eq!(
        resolve(Agentty, &o),
        format!("{}/.agentty/mcp.json", o.home_dir.display())
    );
}

#[test]
fn continue_preserves_non_utf8_file_content() {
    let fixture = Fixture::new();
    let config = fixture.dir.join("config.yaml");
    let before = b"name: local\n# comment \xff\nmcpServers:\n  - name: other\n    command: other\n";
    fs::write(&config, before).unwrap();
    let binary = "/usr/bin/mori";
    assert_eq!(
        agent_client_install_mcp_path(Continue, config.as_os_str(), binary),
        AgentEdit::Ok
    );
    let updated = fs::read(&config).unwrap();
    assert!(updated.starts_with(before));
    assert!(
        updated
            .windows(binary.len())
            .any(|bytes| bytes == binary.as_bytes())
    );
    assert_eq!(
        agent_client_remove_mcp_path(Continue, config.as_os_str(), binary),
        AgentEdit::Ok
    );
    assert_eq!(fs::read(&config).unwrap(), before);
}
