use super::*;
use crate::clients::agent_client_resolve_path;
use crate::install::plan::Plan;

fn scratch(name: &str) -> String {
    let path = std::env::temp_dir().join(format!(
        "mori-registry-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path.to_str().unwrap().to_owned()
}

fn touch(home: &str, relative: &str) {
    let path = std::path::Path::new(home).join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "{}\n").unwrap();
}

fn mkdir(home: &str, relative: &str) {
    std::fs::create_dir_all(std::path::Path::new(home).join(relative)).unwrap();
}

/// A context from the given variables, with no agent command on the path.
fn context(home: &str, vars: &[(&str, &str)]) -> RegistryContext {
    RegistryContext::resolve(
        home.as_ref(),
        &|name, size| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(*value))
                .filter(|value| value.len() < size)
        },
        Box::new(|_| false),
    )
}

fn planned(engine: &mut Engine<'_>) -> serde_json::Value {
    let json = engine.plan.take().unwrap().json(&[]).unwrap();
    serde_json::from_str(&json).unwrap()
}

#[test]
fn omp_agent_dir_follows_profile_then_relocation_then_default() {
    let dir = |vars: &[(&str, &str)]| context("/h", vars).omp_agent_dir;
    assert_eq!(dir(&[]).as_deref(), Some(OsStr::new("/h/.omp/agent")));
    assert_eq!(
        dir(&[("OMP_PROFILE", "work"), ("PI_CODING_AGENT_DIR", "/x")])
            .as_deref(),
        Some(OsStr::new("/h/.omp/profiles/work/agent"))
    );
    assert_eq!(dir(&[("OMP_PROFILE", "../up")]), None);
    assert_eq!(
        dir(&[("OMP_PROFILE", ""), ("PI_CODING_AGENT_DIR", "~/custom")])
            .as_deref(),
        Some(OsStr::new("/h/custom"))
    );
    assert_eq!(dir(&[("PI_CODING_AGENT_DIR", "relative")]), None);
    let long = "p".repeat(BUF_1K);
    assert_eq!(
        context(&long, &[]).omp_agent_dir,
        None,
        "a home that overflows the C buffer resolves nothing"
    );
}

#[test]
fn omp_blocks_fall_back_to_the_default_directory() {
    let relocated = context("/h", &[("PI_CODING_AGENT_DIR", "/opt/omp")]);
    assert_eq!(relocated.omp_dir().as_deref(), Some(OsStr::new("/opt/omp")));
    assert_eq!(
        agent_client_resolve_path(AgentClientId::Omp, &relocated.options()),
        Ok(Some("/opt/omp/mcp.json".to_owned()))
    );
    // An invalid profile leaves the directory unset, and the blocks then
    // use the default one.
    let invalid = context("/h", &[("OMP_PROFILE", "a b")]);
    assert_eq!(
        invalid.omp_dir().as_deref(),
        Some(OsStr::new("/h/.omp/agent"))
    );
    assert_eq!(context(&"h".repeat(BUF_1K), &[]).omp_dir(), None);
}

#[test]
fn environment_paths_expand_against_home_or_are_dropped() {
    let registry = context(
        "/h",
        &[
            ("XDG_CONFIG_HOME", "~/cfg"),
            ("KIMI_CODE_HOME", "/opt/kimi"),
            ("GLAB_CONFIG_DIR", "relative"),
            ("APPDATA", ""),
        ],
    );
    assert_eq!(
        registry.xdg_config_home.as_deref(),
        Some(OsStr::new("/h/cfg"))
    );
    assert_eq!(
        registry.kimi_code_home.as_deref(),
        Some(OsStr::new("/opt/kimi"))
    );
    assert_eq!(registry.glab_config_dir, None);
    assert_eq!(registry.appdata_dir, None);
    assert_eq!(registry.agentty_mcp_config, None);
    assert_eq!(registry.kimi_home(), "/opt/kimi");
    assert_eq!(context("/h", &[]).kimi_home(), "/h/.kimi-code");
    assert_eq!(registry.is_windows, cfg!(windows));
}

#[test]
fn gitlab_and_devin_paths_use_appdata_only_on_windows() {
    let mut registry = context("/h", &[("APPDATA", "C:/Users/u/AppData")]);
    registry.is_windows = false;
    assert_eq!(
        registry.gitlab_hooks_path().as_deref(),
        Some(std::path::Path::new("/h/.gitlab/duo/hooks.json"))
    );
    assert_eq!(
        registry.devin_user_dir().as_deref(),
        Some(std::path::Path::new("/h/.config/devin"))
    );
    registry.is_windows = true;
    assert_eq!(
        registry.gitlab_hooks_path().as_deref(),
        Some(std::path::Path::new(
            "C:/Users/u/AppData/GitLab/duo/hooks.json"
        ))
    );
    assert_eq!(
        registry.devin_user_dir().as_deref(),
        Some(std::path::Path::new("C:/Users/u/AppData/devin"))
    );
    let long = context(&"h".repeat(BUF_1K - 10), &[]);
    assert_eq!(long.gitlab_hooks_path(), None);
    assert_eq!(long.devin_user_dir(), None);
}

#[cfg(unix)]
#[test]
fn a_symlink_is_not_a_present_path() {
    let home = scratch("exists");
    mkdir(&home, "real");
    std::os::unix::fs::symlink(format!("{home}/real"), format!("{home}/link"))
        .unwrap();
    assert!(registry_path_exists(format!("{home}/real").as_ref()));
    assert!(!registry_path_exists(format!("{home}/link").as_ref()));
    assert!(!registry_path_exists(format!("{home}/absent").as_ref()));
    assert!(!registry_path_exists("".as_ref()));
    std::fs::remove_dir_all(home).unwrap();
}

// From cli_detected_agent_summary_includes_registry_clients.
#[test]
fn detected_summary_lists_registry_clients_the_selection_allows() {
    let home = scratch("summary");
    mkdir(&home, ".qoder");
    mkdir(&home, ".agentty");
    let registry = context(&home, &[]);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    let mut any = false;
    engine.print_detected_registry(&registry, &mut any);
    assert!(any);
    engine.selection = Some("claude, agentty".to_owned());
    engine.print_detected_registry(&registry, &mut any);
    engine.selection = Some("claude".to_owned());
    let mut none = false;
    engine.print_detected_registry(&registry, &mut none);
    assert!(!none);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        " Qoder CLI agentty agentty"
    );
    assert!(err.is_empty());
    std::fs::remove_dir_all(home).unwrap();
}

// The parts of cli_agent_client_registry_routes_plan_install_and_uninstall
// and cli_registry_installs_kimi_rovo_amp_durable_context that plan mode
// reaches without the hook and embedded-text ports.
#[test]
fn plan_routes_each_detected_client_to_its_targets() {
    let home = scratch("plan");
    mkdir(&home, ".kimi-code");
    mkdir(&home, ".config/amp");
    mkdir(&home, ".pi/agent");
    mkdir(&home, ".agentty");
    touch(&home, ".bob/mcp.json");
    touch(&home, ".bob/mcp_settings.json");
    touch(&home, "explicit/roo.json");
    let roo = format!("{home}/explicit/roo.json");
    let registry = context(&home, &[("CBM_ROO_CONFIG_PATH", &roo)]);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.plan = Some(Plan::default());
    engine.install_registry_clients(&registry, "/opt/mori", false, false, false);
    let plan = planned(&mut engine);
    let at = |relative: &str| format!("{home}/{relative}");
    assert_eq!(
        plan["config_files_planned"],
        serde_json::json!([
            at(".kimi-code/mcp.json"),
            at(".config/agents/skills/codebase-memory/mcp.json"),
            roo,
            at(".bob/mcp.json"),
            at(".bob/mcp_settings.json"),
            at(".agentty/mcp.json"),
        ])
    );
    assert_eq!(
        plan["hooks_planned"],
        serde_json::json!([{
            "agent": "Kimi Code CLI",
            "path": at(".kimi-code/config.toml"),
        }])
    );
    assert_eq!(
        plan["skill_files_planned"],
        serde_json::json!([
            at(".kimi-code/skills/codebase-memory/SKILL.md"),
            at(".config/agents/skills/codebase-memory/SKILL.md"),
            at(".bob/skills/codebase-memory/SKILL.md"),
            at(".pi/agent/skills/codebase-memory/SKILL.md"),
            at(".agentty/skills/codebase-memory/SKILL.md"),
        ])
    );
    assert_eq!(
        plan["instruction_files_planned"],
        serde_json::json!([
            at(".kimi-code/AGENTS.md"),
            at(".kimi-code/skills/codebase-memory/SKILL.md"),
            at(".config/amp/AGENTS.md"),
            at(".config/agents/skills/codebase-memory/SKILL.md"),
            at(".bob/rules/codebase-memory.md"),
            at(".bob/skills/codebase-memory/SKILL.md"),
            at(".bob/rules/codebase-memory.md"),
            at(".pi/agent/AGENTS.md"),
            at(".pi/agent/skills/codebase-memory/SKILL.md"),
            at(".pi/agent/extensions/cbmem.ts"),
            at(".agentty/skills/codebase-memory/SKILL.md"),
        ])
    );
    assert!(out.is_empty() && err.is_empty());
    std::fs::remove_dir_all(home).unwrap();
}

// From cli_clients_selector_filters_registry_installs_issue1798.
#[test]
fn plan_skips_registry_clients_the_selection_leaves_out() {
    let home = scratch("select");
    mkdir(&home, ".kimi-code");
    mkdir(&home, ".config/amp");
    let registry = context(&home, &[]);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.plan = Some(Plan::default());
    engine.selection = Some("codex,amp".to_owned());
    engine.install_registry_clients(&registry, "/opt/mori", false, false, false);
    let plan = planned(&mut engine);
    assert_eq!(
        plan["config_files_planned"],
        serde_json::json!([format!(
            "{home}/.config/agents/skills/codebase-memory/mcp.json"
        )])
    );
    assert_eq!(plan["hooks_planned"], serde_json::json!([]));
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn dry_runs_name_the_mcp_config_and_write_nothing() {
    let home = scratch("dry");
    mkdir(&home, ".tabnine");
    mkdir(&home, ".gitlab/duo");
    let registry = context(&home, &[]);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    // Tabnine has no durable context, so the install reaches no hook port.
    engine.selection = Some("tabnine".to_owned());
    engine.install_registry_clients(&registry, "/opt/mori", false, false, true);
    // Uninstall ignores the selection.
    engine.uninstall_registry_clients(&registry, true);
    assert_eq!((engine.install_errors, engine.uninstall_errors), (0, 0));
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!(
            concat!(
                "Tabnine:\n",
                "  mcp: {home}/.tabnine/mcp_servers.json\n",
                "GitLab Duo CLI:\n",
                "  mcp: no canonical entry to remove from {home}/.gitlab/duo/mcp.json\n",
                "  hook: no canonical SessionStart entry to remove\n",
                "Tabnine:\n",
                "  mcp: no canonical entry to remove from {home}/.tabnine/mcp_servers.json\n",
            ),
            home = home
        )
    );
    assert!(err.is_empty());
    assert!(
        !std::path::Path::new(&home)
            .join(".tabnine/mcp_servers.json")
            .exists()
    );
    std::fs::remove_dir_all(home).unwrap();
}

#[cfg(unix)]
#[test]
fn registry_resolves_and_edits_non_utf8_environment_paths() {
    use std::os::unix::ffi::OsStrExt;
    let home = scratch("byte-path");
    let root = std::path::Path::new(&home).join(OsStr::from_bytes(b"xdg-\xff"));
    let registry = RegistryContext::resolve(
        home.as_ref(),
        &|name, _| {
            (name == "XDG_CONFIG_HOME").then(|| root.clone().into_os_string())
        },
        Box::new(|_| false),
    );
    let config = root.join("gitlab/duo/mcp.json");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, b"{}").unwrap();
    let profile = crate::clients::agent_client_by_id(AgentClientId::GitlabDuo);
    assert_eq!(
        resolve_path(profile, &registry.options()).as_deref(),
        Some(config.as_os_str())
    );
    assert!(agent_client_detect(profile.id, &registry.options()));
    let binary = "/opt/mori";
    assert_eq!(
        profile.install_mcp.unwrap()(profile.id, config.as_os_str(), binary),
        AgentEdit::Ok
    );
    assert!(std::fs::read_to_string(&config).unwrap().contains(binary));
    assert_eq!(
        profile.remove_mcp.unwrap()(profile.id, config.as_os_str(), binary),
        AgentEdit::Ok
    );
    assert!(!std::fs::read_to_string(&config).unwrap().contains(binary));
    assert!(!std::path::Path::new(&home).join(".gitlab").exists());
    std::fs::remove_dir_all(home).unwrap();
}
