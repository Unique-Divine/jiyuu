//! Editor agents: Zed, KiloCode, VS Code, Cursor, Windsurf, OpenClaw, Kiro
//! and Junie.

use super::shared::installed_binary_path;
use super::{
    DIR_MODE, Engine, ProfileSet, env, file_exists, home_dir,
    prepare_config_parent, say,
};
use crate::client_config::{
    self, AgentEdit, LegacyVerifyAgent, legacy_verify_agent_content,
};
use crate::clients::{
    DetectedAgents, GraphDialect, kiro_home_dir, openclaw_config_path,
    openclaw_workspace_path, zed_config_dir, zed_instructions_path,
};

/// `cbm_json_like_add_unique_string`: true for `CLI_OK`.
fn json_like_add_unique_string(file: &str, key: &str, value: &str) -> bool {
    let _ = (file, key, value);
    todo!(
        "needs pub(crate): config_json_like/abi.rs cbm_json_like_add_unique_string"
    )
}

/// `cbm_json_like_remove_string`: true for `CLI_OK`.
fn json_like_remove_string(file: &str, key: &str, value: &str) -> bool {
    let _ = (file, key, value);
    todo!(
        "needs pub(crate): config_json_like/abi.rs cbm_json_like_remove_string"
    )
}

/// `cbm_app_config_dir`: `%APPDATA%` on Windows, else `$XDG_CONFIG_HOME`,
/// falling back to the directory under the process home.
fn app_config_dir() -> Option<String> {
    let name = if cfg!(windows) {
        "APPDATA"
    } else {
        "XDG_CONFIG_HOME"
    };
    if let Some(value) = env(name, 256).filter(|value| !value.is_empty()) {
        #[cfg(windows)]
        let value = normalize_path_sep(value);
        return Some(value);
    }
    let suffix = if cfg!(windows) {
        "AppData/Roaming"
    } else {
        ".config"
    };
    home_dir().map(|home| format!("{home}/{suffix}"))
}

/// `cbm_normalize_path_sep`: forward slashes and an upper-case drive letter.
#[cfg(windows)]
fn normalize_path_sep(path: String) -> String {
    let mut path = path.replace('\\', "/").into_bytes();
    if path.len() >= 2
        && path[0].is_ascii_lowercase()
        && path[1] == b':'
        && path.get(2).is_none_or(|byte| *byte == b'/')
    {
        path[0] = path[0].to_ascii_uppercase();
    }
    String::from_utf8(path).unwrap_or_default()
}

/// The `Code/User` directory of VS Code.
fn vscode_user_dir(home: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("{home}/Library/Application Support/Code/User")
    } else {
        // glibc prints a null string argument this way.
        let config = app_config_dir().unwrap_or_else(|| "(null)".to_owned());
        format!("{config}/Code/User")
    }
}

/// The MCP config and rules file of releases that targeted the retired
/// Kilo Code extension storage in VS Code.
fn kilo_legacy_paths(home: &str) -> (String, String) {
    let code = if cfg!(target_os = "macos") {
        "Library/Application Support/Code"
    } else if cfg!(windows) {
        "AppData/Roaming/Code"
    } else {
        ".config/Code"
    };
    (
        format!(
            "{home}/{code}/User/globalStorage/kilocode.kilo-code/settings/mcp_settings.json"
        ),
        format!("{home}/.kilocode/rules/codebase-memory-mcp.md"),
    )
}

/// The `mcp.json` path of every profile directory under
/// `Code/User/profiles`, in the order the OS lists them. Empty when the
/// directory is absent.
fn vscode_profile_configs(code_user: &str) -> Vec<String> {
    let profiles_dir = format!("{code_user}/profiles");
    let Ok(entries) = std::fs::read_dir(&profiles_dir) else {
        return Vec::new();
    };
    entries
        .map_while(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .map(|name| format!("{profiles_dir}/{name}"))
        .filter(|profile| {
            std::fs::metadata(profile).is_ok_and(|state| state.is_dir())
        })
        .map(|profile| format!("{profile}/mcp.json"))
        .collect()
}

impl Engine<'_> {
    /// `install_windsurf_config`.
    fn install_windsurf_config(
        &mut self,
        binary_path: &str,
        config_path: &str,
        rules_path: &str,
        dry_run: bool,
    ) {
        if self.planning() {
            self.plan_record("Windsurf", "mcp_config", config_path);
            self.plan_record("Windsurf", "instructions", rules_path);
            return;
        }
        say!(self, "Windsurf:");
        if !dry_run {
            if !prepare_config_parent(config_path)
                || client_config::install_editor_mcp(binary_path, config_path)
                    != AgentEdit::Ok
            {
                self.record_error(false, "Windsurf", "mcp_install", config_path);
            }
            if !prepare_config_parent(rules_path)
                || client_config::upsert_windsurf_rules(
                    rules_path,
                    client_config::agent_instructions(),
                ) != AgentEdit::Ok
            {
                self.record_error(
                    false,
                    "Windsurf",
                    "instructions_install",
                    rules_path,
                );
            }
        }
        say!(self, "  mcp: {config_path}");
        say!(self, "  instructions: {rules_path}");
    }

    /// `install_vscode_profile_configs`: a named profile does not read the
    /// default `mcp.json`, so each existing profile gets its own.
    fn install_vscode_profile_configs(
        &mut self,
        code_user: &str,
        binary_path: &str,
        dry_run: bool,
    ) {
        for config_path in vscode_profile_configs(code_user) {
            self.install_generic_agent_config(
                "VS Code",
                binary_path,
                &config_path,
                None,
                dry_run,
                client_config::install_vscode_mcp,
            );
        }
    }

    /// `uninstall_vscode_profile_configs`.
    fn uninstall_vscode_profile_configs(
        &mut self,
        code_user: &str,
        binary_path: &str,
        dry_run: bool,
    ) {
        for config_path in vscode_profile_configs(code_user) {
            if !dry_run
                && client_config::remove_vscode_mcp_owned(
                    binary_path,
                    &config_path,
                ) != AgentEdit::Ok
            {
                self.record_error(
                    true,
                    "VS Code",
                    "profile_mcp_uninstall",
                    &config_path,
                );
            }
        }
    }

    /// `install_editor_agent_configs`.
    pub(in crate::install) fn install_editor_agent_configs(
        &mut self,
        agents: &DetectedAgents,
        home: &str,
        binary_path: &str,
        force: bool,
        dry_run: bool,
    ) {
        if agents.zed {
            let config_dir = zed_config_dir(home);
            let ip = zed_instructions_path(home);
            let cp = format!("{config_dir}/settings.json");
            let skills_dir = format!("{home}/.agents/skills");
            self.install_generic_agent_config(
                "Zed",
                binary_path,
                &cp,
                Some(&ip),
                dry_run,
                client_config::install_zed_mcp,
            );
            self.install_agent_skill("Zed", &skills_dir, force, dry_run);
        }
        if agents.kilocode {
            let cp = format!("{home}/.config/kilo/kilo.jsonc");
            let ip = format!("{home}/.config/kilo/rules/codebase-memory-mcp.md");
            let ap = format!("{home}/.config/kilo/agents/codebase-memory.md");
            self.install_generic_agent_config(
                "KiloCode",
                binary_path,
                &cp,
                Some(&ip),
                dry_run,
                client_config::upsert_kilo_mcp,
            );
            self.install_tiered_agent_profiles(
                ProfileSet {
                    label: "KiloCode",
                    verify_path: &ap,
                    binary_path: Some(binary_path),
                    legacy_verify_content: Some(legacy_verify_agent_content(
                        LegacyVerifyAgent::Kilo,
                    )),
                    dialect: GraphDialect::Kilo,
                    force_handoff: false,
                },
                dry_run,
            );
            if !dry_run && !self.planning() {
                if !json_like_add_unique_string(&cp, "instructions", &ip) {
                    self.record_error(
                        false,
                        "KiloCode",
                        "instruction_reference_install",
                        &cp,
                    );
                }
                let (legacy_cp, legacy_ip) = kilo_legacy_paths(home);
                if file_exists(&legacy_cp)
                    && client_config::remove_editor_mcp_owned(
                        binary_path,
                        &legacy_cp,
                    ) != AgentEdit::Ok
                {
                    self.record_error(
                        false,
                        "KiloCode",
                        "legacy_mcp_cleanup",
                        &legacy_cp,
                    );
                }
                if file_exists(&legacy_ip)
                    && client_config::remove_instructions(&legacy_ip)
                        != AgentEdit::Ok
                {
                    self.record_error(
                        false,
                        "KiloCode",
                        "legacy_rules_cleanup",
                        &legacy_ip,
                    );
                }
            }
        }
        if agents.vscode {
            let code_user = vscode_user_dir(home);
            let cp = format!("{code_user}/mcp.json");
            self.install_generic_agent_config(
                "VS Code",
                binary_path,
                &cp,
                None,
                dry_run,
                client_config::install_vscode_mcp,
            );
            self.install_vscode_profile_configs(
                &code_user,
                binary_path,
                dry_run,
            );
        }
        if agents.cursor {
            let cp = format!("{home}/.cursor/mcp.json");
            let skills_dir = format!("{home}/.cursor/skills");
            let ap = format!("{home}/.cursor/agents/codebase-memory.md");
            self.install_generic_agent_config(
                "Cursor",
                binary_path,
                &cp,
                None,
                dry_run,
                client_config::install_editor_mcp,
            );
            self.install_agent_skill("Cursor", &skills_dir, force, dry_run);
            // No hook: Cursor's sessionStart context delivery races in the
            // IDE, so the skill and the subagents carry the context.
            self.install_tiered_agent_profiles(
                ProfileSet {
                    label: "Cursor",
                    verify_path: &ap,
                    binary_path: Some(binary_path),
                    legacy_verify_content: Some(legacy_verify_agent_content(
                        LegacyVerifyAgent::Cursor,
                    )),
                    dialect: GraphDialect::Cursor,
                    force_handoff: false,
                },
                dry_run,
            );
        }
        if agents.windsurf {
            let cp = format!("{home}/.codeium/windsurf/mcp_config.json");
            let ip =
                format!("{home}/.codeium/windsurf/memories/global_rules.md");
            self.install_windsurf_config(binary_path, &cp, &ip, dry_run);
        }
        if agents.openclaw {
            self.install_openclaw_config(home, binary_path, dry_run);
        }
        if agents.kiro {
            let kiro_home = kiro_home_dir(home);
            let cp = format!("{kiro_home}/settings/mcp.json");
            let ip = format!("{kiro_home}/steering/codebase-memory.md");
            let skills_dir = format!("{kiro_home}/skills");
            let ap = format!("{kiro_home}/agents/codebase-memory.json");
            self.install_generic_agent_config(
                "Kiro",
                binary_path,
                &cp,
                Some(&ip),
                dry_run,
                client_config::install_editor_mcp,
            );
            self.install_agent_skill("Kiro", &skills_dir, force, dry_run);
            let legacy_agent_content =
                client_config::legacy_kiro_verify_agent_content(binary_path);
            if legacy_agent_content.is_none() {
                self.record_error(false, "Kiro", "legacy_agent_build", &ap);
            }
            self.install_tiered_agent_profiles(
                ProfileSet {
                    label: "Kiro",
                    verify_path: &ap,
                    binary_path: Some(binary_path),
                    legacy_verify_content: legacy_agent_content.as_deref(),
                    dialect: GraphDialect::Kiro,
                    force_handoff: false,
                },
                dry_run,
            );
        }
        if agents.junie {
            let cp = format!("{home}/.junie/mcp/mcp.json");
            let sd = format!("{home}/.junie/mcp");
            let skills_dir = format!("{home}/.junie/skills");
            let agent_path = format!("{home}/.junie/agents/codebase-memory.md");
            if !dry_run && !self.planning() {
                client_config::mkdirp(&sd, DIR_MODE);
            }
            let direct_profiles_ready = self.install_generic_agent_config(
                "Junie",
                binary_path,
                &cp,
                None,
                dry_run,
                client_config::upsert_junie_mcp,
            );
            self.install_agent_skill("Junie", &skills_dir, force, dry_run);
            if !direct_profiles_ready && !self.planning() {
                say!(
                    self,
                    "  subagents: direct MCP withheld; installed parent-handoff profiles"
                );
            }
            self.install_tiered_agent_profiles(
                ProfileSet {
                    label: "Junie",
                    verify_path: &agent_path,
                    binary_path: Some(binary_path),
                    legacy_verify_content: Some(legacy_verify_agent_content(
                        LegacyVerifyAgent::Junie,
                    )),
                    dialect: GraphDialect::Junie,
                    force_handoff: !direct_profiles_ready,
                },
                dry_run,
            );
        }
    }

    /// The OpenClaw block of `install_editor_agent_configs`.
    fn install_openclaw_config(
        &mut self,
        home: &str,
        binary_path: &str,
        dry_run: bool,
    ) {
        let Some(cp) = openclaw_config_path(home) else {
            let _ = writeln!(
                self.err,
                "  warning: OpenClaw config path could not be resolved"
            );
            return;
        };
        let workspace = openclaw_workspace_path(home, &cp);
        self.install_generic_agent_config(
            "OpenClaw",
            binary_path,
            &cp,
            None,
            dry_run,
            client_config::install_openclaw_mcp,
        );
        if !self.hooks && !self.planning() {
            if !dry_run
                && file_exists(&cp)
                && client_config::remove_openclaw_compaction(&cp)
                    != AgentEdit::Ok
            {
                self.record_error(false, "OpenClaw", "hook_disable", &cp);
            }
            self.print_hooks_skipped();
        }
        let Some(workspace) = workspace else {
            if !self.planning() {
                let _ = writeln!(
                    self.err,
                    "  warning: OpenClaw workspace is ambiguous; skipped AGENTS.md, \
                     TOOLS.md, and compaction augmentation"
                );
            }
            return;
        };
        let agents_path = format!("{workspace}/AGENTS.md");
        let tools_path = format!("{workspace}/TOOLS.md");
        if self.planning() {
            self.plan_record("OpenClaw", "instructions", &agents_path);
            self.plan_record("OpenClaw", "instructions", &tools_path);
            self.plan_record("OpenClaw", "hook", &cp);
            return;
        }
        let mut compaction_installed = true;
        if !dry_run {
            if client_config::upsert_instructions(
                &agents_path,
                client_config::agent_instructions(),
            ) != AgentEdit::Ok
            {
                self.record_error(
                    false,
                    "OpenClaw",
                    "instructions_install",
                    &agents_path,
                );
            }
            if client_config::upsert_instructions(
                &tools_path,
                client_config::agent_instructions(),
            ) != AgentEdit::Ok
            {
                self.record_error(
                    false,
                    "OpenClaw",
                    "tools_context_install",
                    &tools_path,
                );
            }
            if self.hooks
                && client_config::upsert_openclaw_compaction(&cp)
                    != AgentEdit::Ok
            {
                compaction_installed = false;
                self.record_error(false, "OpenClaw", "compaction_install", &cp);
            }
        }
        say!(self, "  instructions: {agents_path}");
        say!(self, "  tools context: {tools_path}");
        if self.hooks && compaction_installed {
            say!(self, "  compaction: reinjects Codebase Memory");
        } else if self.hooks {
            say!(
                self,
                "  compaction: could not update exact-owned augmentation"
            );
        }
    }

    /// `uninstall_editor_agents`.
    pub(in crate::install) fn uninstall_editor_agents(
        &mut self,
        agents: &DetectedAgents,
        home: &str,
        dry_run: bool,
    ) {
        let installed_binary = installed_binary_path(home);
        if agents.zed {
            let config_dir = zed_config_dir(home);
            let ip = zed_instructions_path(home);
            let cp = format!("{config_dir}/settings.json");
            let skills_dir = format!("{home}/.agents/skills");
            self.uninstall_agent_mcp_instr(
                "Zed",
                &cp,
                Some(&ip),
                dry_run,
                client_config::remove_zed_mcp_owned,
            );
            self.uninstall_agent_skill("Zed", &skills_dir, dry_run);
        }
        if agents.kilocode {
            let cp = format!("{home}/.config/kilo/kilo.jsonc");
            let ip = format!("{home}/.config/kilo/rules/codebase-memory-mcp.md");
            let ap = format!("{home}/.config/kilo/agents/codebase-memory.md");
            if !dry_run {
                if client_config::remove_kilo_mcp_owned(&installed_binary, &cp)
                    != AgentEdit::Ok
                {
                    self.record_error(true, "KiloCode", "mcp_uninstall", &cp);
                }
                if !json_like_remove_string(&cp, "instructions", &ip) {
                    self.record_error(
                        true,
                        "KiloCode",
                        "instruction_reference_uninstall",
                        &cp,
                    );
                }
                if client_config::remove_instructions(&ip) != AgentEdit::Ok {
                    self.record_error(
                        true,
                        "KiloCode",
                        "instructions_uninstall",
                        &ip,
                    );
                }
                let (legacy_cp, legacy_ip) = kilo_legacy_paths(home);
                if file_exists(&legacy_cp)
                    && client_config::remove_editor_mcp_owned(
                        &installed_binary,
                        &legacy_cp,
                    ) != AgentEdit::Ok
                {
                    self.record_error(
                        true,
                        "KiloCode",
                        "legacy_mcp_uninstall",
                        &legacy_cp,
                    );
                }
                if file_exists(&legacy_ip)
                    && client_config::remove_instructions(&legacy_ip)
                        != AgentEdit::Ok
                {
                    self.record_error(
                        true,
                        "KiloCode",
                        "legacy_rules_uninstall",
                        &legacy_ip,
                    );
                }
            }
            self.uninstall_tiered_agent_profiles(
                ProfileSet {
                    label: "KiloCode",
                    verify_path: &ap,
                    binary_path: None,
                    legacy_verify_content: Some(legacy_verify_agent_content(
                        LegacyVerifyAgent::Kilo,
                    )),
                    dialect: GraphDialect::Kilo,
                    force_handoff: false,
                },
                dry_run,
            );
            say!(self, "KiloCode: removed MCP config + instruction reference");
        }
        if agents.vscode {
            let code_user = vscode_user_dir(home);
            let cp = format!("{code_user}/mcp.json");
            self.uninstall_agent_mcp_instr(
                "VS Code",
                &cp,
                None,
                dry_run,
                client_config::remove_vscode_mcp_owned,
            );
            self.uninstall_vscode_profile_configs(
                &code_user,
                &installed_binary,
                dry_run,
            );
        }
        if agents.cursor {
            let cp = format!("{home}/.cursor/mcp.json");
            let skills_dir = format!("{home}/.cursor/skills");
            let ap = format!("{home}/.cursor/agents/codebase-memory.md");
            self.uninstall_agent_mcp_instr(
                "Cursor",
                &cp,
                None,
                dry_run,
                client_config::remove_editor_mcp_owned,
            );
            self.uninstall_agent_skill("Cursor", &skills_dir, dry_run);
            self.uninstall_tiered_agent_profiles(
                ProfileSet {
                    label: "Cursor",
                    verify_path: &ap,
                    binary_path: None,
                    legacy_verify_content: Some(legacy_verify_agent_content(
                        LegacyVerifyAgent::Cursor,
                    )),
                    dialect: GraphDialect::Cursor,
                    force_handoff: false,
                },
                dry_run,
            );
        }
        if agents.windsurf {
            let cp = format!("{home}/.codeium/windsurf/mcp_config.json");
            let ip =
                format!("{home}/.codeium/windsurf/memories/global_rules.md");
            self.uninstall_agent_mcp_instr(
                "Windsurf",
                &cp,
                Some(&ip),
                dry_run,
                client_config::remove_editor_mcp_owned,
            );
        }
        if agents.openclaw
            && let Some(cp) = openclaw_config_path(home)
        {
            let workspace = openclaw_workspace_path(home, &cp);
            self.uninstall_agent_mcp_instr(
                "OpenClaw",
                &cp,
                None,
                dry_run,
                client_config::remove_openclaw_mcp_owned,
            );
            if !dry_run
                && client_config::remove_openclaw_compaction(&cp)
                    != AgentEdit::Ok
            {
                self.record_error(true, "OpenClaw", "compaction_uninstall", &cp);
            }
            if let Some(workspace) = workspace {
                let agents_path = format!("{workspace}/AGENTS.md");
                let tools_path = format!("{workspace}/TOOLS.md");
                if !dry_run {
                    if client_config::remove_instructions(&agents_path)
                        != AgentEdit::Ok
                    {
                        self.record_error(
                            true,
                            "OpenClaw",
                            "instructions_uninstall",
                            &agents_path,
                        );
                    }
                    if client_config::remove_instructions(&tools_path)
                        != AgentEdit::Ok
                    {
                        self.record_error(
                            true,
                            "OpenClaw",
                            "tools_context_uninstall",
                            &tools_path,
                        );
                    }
                }
                say!(
                    self,
                    "  removed workspace instructions + compaction augmentation"
                );
            } else {
                say!(
                    self,
                    "  removed compaction augmentation; workspace instructions unresolved"
                );
            }
        }
        if agents.kiro {
            let kiro_home = kiro_home_dir(home);
            let cp = format!("{kiro_home}/settings/mcp.json");
            let ip = format!("{kiro_home}/steering/codebase-memory.md");
            let skills_dir = format!("{kiro_home}/skills");
            let ap = format!("{kiro_home}/agents/codebase-memory.json");
            self.uninstall_agent_mcp_instr(
                "Kiro",
                &cp,
                Some(&ip),
                dry_run,
                client_config::remove_editor_mcp_owned,
            );
            self.uninstall_agent_skill("Kiro", &skills_dir, dry_run);
            let legacy_agent_content =
                client_config::legacy_kiro_verify_agent_content(
                    &installed_binary,
                );
            if legacy_agent_content.is_none() {
                self.record_error(true, "Kiro", "legacy_agent_build", &ap);
            }
            self.uninstall_tiered_agent_profiles(
                ProfileSet {
                    label: "Kiro",
                    verify_path: &ap,
                    binary_path: Some(&installed_binary),
                    legacy_verify_content: legacy_agent_content.as_deref(),
                    dialect: GraphDialect::Kiro,
                    force_handoff: false,
                },
                dry_run,
            );
        }
        if agents.junie {
            let cp = format!("{home}/.junie/mcp/mcp.json");
            let skills_dir = format!("{home}/.junie/skills");
            let agent_path = format!("{home}/.junie/agents/codebase-memory.md");
            self.uninstall_agent_mcp_instr(
                "Junie",
                &cp,
                None,
                dry_run,
                client_config::remove_junie_mcp_owned,
            );
            self.uninstall_agent_skill("Junie", &skills_dir, dry_run);
            self.uninstall_tiered_agent_profiles(
                ProfileSet {
                    label: "Junie",
                    verify_path: &agent_path,
                    binary_path: None,
                    legacy_verify_content: Some(legacy_verify_agent_content(
                        LegacyVerifyAgent::Junie,
                    )),
                    dialect: GraphDialect::Junie,
                    force_handoff: false,
                },
                dry_run,
            );
        }
    }
}

#[cfg(test)]
#[path = "editor_agents_test.rs"]
mod tests;
