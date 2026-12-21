//! Editor agents: Zed, KiloCode, VS Code, Cursor, Windsurf, OpenClaw, Kiro
//! and Junie.

use super::shared::{Before, installed_binary_path};
use super::{
    DIR_MODE, Engine, ProfileSet, file_exists, home_path, prepare_config_parent,
    say,
};
use super::{json_like_add_unique_string, json_like_remove_string};
use crate::client_config::{
    self, AgentEdit, LegacyVerifyAgent, legacy_verify_agent_content,
};
use crate::clients::{
    DetectedAgents, GraphDialect, kiro_config_path, openclaw_config_file,
    openclaw_workspace_dir, zed_config_path, zed_instructions_path,
};
use crate::install::engine::append_path;
use std::path::{Path, PathBuf};

/// `cbm_app_config_dir`: `%APPDATA%` on Windows, else `$XDG_CONFIG_HOME`,
/// falling back to the directory under the process home.
fn app_config_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let (configured, suffix) = (
        super::env_text("APPDATA", 256)
            .map(super::normalize_path_sep)
            .map(PathBuf::from),
        "AppData/Roaming",
    );
    #[cfg(not(windows))]
    let (configured, suffix) = (
        super::env("XDG_CONFIG_HOME", 256).map(PathBuf::from),
        ".config",
    );
    configured
        .filter(|value| !value.as_os_str().is_empty())
        .or_else(|| home_path().map(|home| append_path(&home, suffix)))
}

/// The `Code/User` directory of VS Code.
fn vscode_user_dir(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        append_path(home, "Library/Application Support/Code/User")
    } else {
        // glibc prints a null string argument this way.
        let config = app_config_dir().unwrap_or_else(|| "(null)".into());
        append_path(&config, "Code/User")
    }
}

/// The MCP config and rules file of releases that targeted the retired
/// Kilo Code extension storage in VS Code.
fn kilo_legacy_paths(home: &Path) -> (PathBuf, PathBuf) {
    let code = if cfg!(target_os = "macos") {
        "Library/Application Support/Code"
    } else if cfg!(windows) {
        "AppData/Roaming/Code"
    } else {
        ".config/Code"
    };
    (
        append_path(
            home,
            &format!(
                "{code}/User/globalStorage/kilocode.kilo-code/settings/mcp_settings.json"
            ),
        ),
        append_path(home, ".kilocode/rules/codebase-memory-mcp.md"),
    )
}

/// The `mcp.json` path of every profile directory under
/// `Code/User/profiles`, in the order the OS lists them. Empty when the
/// directory is absent.
fn vscode_profile_configs(code_user: &Path) -> Vec<PathBuf> {
    let profiles_dir = append_path(code_user, "profiles");
    let Ok(entries) = std::fs::read_dir(&profiles_dir) else {
        return Vec::new();
    };
    entries
        .map_while(Result::ok)
        .map(|entry| {
            let mut profile = profiles_dir.clone().into_os_string();
            profile.push("/");
            profile.push(entry.file_name());
            PathBuf::from(profile)
        })
        .filter(|profile| {
            std::fs::metadata(profile).is_ok_and(|state| state.is_dir())
        })
        .map(|profile| append_path(&profile, "mcp.json"))
        .collect()
}

impl Engine<'_> {
    /// `install_windsurf_config`.
    fn install_windsurf_config(
        &mut self,
        binary_path: &str,
        config_path: &Path,
        rules_path: &Path,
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
                || client_config::install_editor_mcp_path(
                    binary_path,
                    config_path,
                ) != AgentEdit::Ok
            {
                self.record_error(false, "Windsurf", "mcp_install", config_path);
            }
            if !prepare_config_parent(rules_path)
                || client_config::upsert_windsurf_rules(
                    rules_path,
                    client_config::AGENT_INSTRUCTIONS,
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
        say!(
            self,
            "  mcp: {config_path}",
            config_path = crate::install::engine::shown(&config_path)
        );
        say!(
            self,
            "  instructions: {rules_path}",
            rules_path = crate::install::engine::shown(&rules_path)
        );
    }

    /// `install_vscode_profile_configs`: a named profile does not read the
    /// default `mcp.json`, so each existing profile gets its own.
    fn install_vscode_profile_configs(
        &mut self,
        code_user: &Path,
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
        code_user: &Path,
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
        home: &std::path::Path,
        binary_path: &str,
        force: bool,
        dry_run: bool,
    ) {
        if agents.zed
            && let Some(config_dir) =
                self.addressable(false, "Zed", zed_config_path(home))
        {
            let ip = zed_instructions_path(home);
            let cp = crate::install::engine::append_path(
                &config_dir,
                "settings.json",
            );
            let skills_dir = append_path(home, ".agents/skills");
            self.install_generic_agent_config_path(
                "Zed",
                binary_path,
                &cp,
                Some(std::path::Path::new(&ip)),
                dry_run,
                |binary, path| client_config::install_zed_mcp_path(binary, path),
            );
            self.install_agent_skill("Zed", &skills_dir, force, dry_run);
        }
        if agents.kilocode {
            let cp = append_path(home, ".config/kilo/kilo.jsonc");
            let ip =
                append_path(home, ".config/kilo/rules/codebase-memory-mcp.md");
            let ap = append_path(home, ".config/kilo/agents/codebase-memory.md");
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
                    verify_path: ap.as_ref(),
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
                if json_like_add_unique_string(&cp, "instructions", &ip) != 0 {
                    self.record_error(
                        false,
                        "KiloCode",
                        "instruction_reference_install",
                        &cp,
                    );
                }
                let (legacy_cp, legacy_ip) = kilo_legacy_paths(home);
                if file_exists(&legacy_cp)
                    && client_config::remove_editor_mcp_owned_path(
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
                    && client_config::remove_instructions_path(&legacy_ip)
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
            let cp = append_path(&code_user, "mcp.json");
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
            let cp = append_path(home, ".cursor/mcp.json");
            let skills_dir = append_path(home, ".cursor/skills");
            let ap = append_path(home, ".cursor/agents/codebase-memory.md");
            self.install_generic_agent_config(
                "Cursor",
                binary_path,
                &cp,
                None,
                dry_run,
                |binary, path| {
                    client_config::install_editor_mcp_path(binary, path)
                },
            );
            self.install_agent_skill("Cursor", &skills_dir, force, dry_run);
            // No hook: Cursor's sessionStart context delivery races in the
            // IDE, so the skill and the subagents carry the context.
            self.install_tiered_agent_profiles(
                ProfileSet {
                    label: "Cursor",
                    verify_path: ap.as_ref(),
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
            let cp = append_path(home, ".codeium/windsurf/mcp_config.json");
            let ip =
                append_path(home, ".codeium/windsurf/memories/global_rules.md");
            self.install_windsurf_config(binary_path, &cp, &ip, dry_run);
        }
        if agents.openclaw {
            self.install_openclaw_config(home, binary_path, dry_run);
        }
        if agents.kiro
            && let Some(kiro_home) =
                self.addressable(false, "Kiro", kiro_config_path(home))
        {
            let cp = crate::install::engine::append_path(
                &kiro_home,
                "settings/mcp.json",
            );
            let ip = crate::install::engine::append_path(
                &kiro_home,
                "steering/codebase-memory.md",
            );
            let skills_dir =
                crate::install::engine::append_path(&kiro_home, "skills");
            let ap = crate::install::engine::append_path(
                &kiro_home,
                "agents/codebase-memory.json",
            );
            self.install_generic_agent_config_path(
                "Kiro",
                binary_path,
                &cp,
                Some(&ip),
                dry_run,
                |binary, path| {
                    client_config::install_editor_mcp_path(binary, path)
                },
            );
            self.install_agent_skill_path("Kiro", &skills_dir, force, dry_run);
            let legacy_agent_content =
                client_config::legacy_kiro_verify_agent_content(binary_path);
            if legacy_agent_content.is_none() {
                self.record_error(false, "Kiro", "legacy_agent_build", &ap);
            }
            self.install_tiered_agent_profiles(
                ProfileSet {
                    label: "Kiro",
                    verify_path: ap.as_os_str(),
                    binary_path: Some(binary_path),
                    legacy_verify_content: legacy_agent_content.as_deref(),
                    dialect: GraphDialect::Kiro,
                    force_handoff: false,
                },
                dry_run,
            );
        }
        if agents.junie {
            let cp = append_path(home, ".junie/mcp/mcp.json");
            let sd = append_path(home, ".junie/mcp");
            let skills_dir = append_path(home, ".junie/skills");
            let agent_path =
                append_path(home, ".junie/agents/codebase-memory.md");
            if !dry_run && !self.planning() {
                client_config::mkdirp_path(sd.as_os_str(), DIR_MODE);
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
                    verify_path: agent_path.as_ref(),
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
        home: &std::path::Path,
        binary_path: &str,
        dry_run: bool,
    ) {
        let Some(cp) = openclaw_config_file(home) else {
            let _ = writeln!(
                self.err,
                "  warning: OpenClaw config path could not be resolved"
            );
            return;
        };
        let workspace = openclaw_workspace_dir(home, &cp);
        self.install_generic_agent_config_path(
            "OpenClaw",
            binary_path,
            &cp,
            None,
            dry_run,
            |binary, path| {
                client_config::install_openclaw_mcp_path(binary, path)
            },
        );
        if !self.hooks && !self.planning() {
            if !dry_run
                && std::fs::metadata(&cp).is_ok()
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
        let agents_path =
            crate::install::engine::append_path(&workspace, "AGENTS.md");
        let tools_path =
            crate::install::engine::append_path(&workspace, "TOOLS.md");
        if self.planning() {
            self.plan_record("OpenClaw", "instructions", &agents_path);
            self.plan_record("OpenClaw", "instructions", &tools_path);
            self.plan_record("OpenClaw", "hook", &cp);
            return;
        }
        let mut compaction_installed = true;
        if !dry_run {
            if client_config::upsert_instructions_path(
                &agents_path,
                client_config::AGENT_INSTRUCTIONS,
            ) != AgentEdit::Ok
            {
                self.record_error(
                    false,
                    "OpenClaw",
                    "instructions_install",
                    &agents_path,
                );
            }
            if client_config::upsert_instructions_path(
                &tools_path,
                client_config::AGENT_INSTRUCTIONS,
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
        say!(
            self,
            "  instructions: {}",
            crate::install::engine::shown(&agents_path)
        );
        say!(
            self,
            "  tools context: {}",
            crate::install::engine::shown(&tools_path)
        );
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
        home: &std::path::Path,
        dry_run: bool,
    ) {
        let installed_binary = installed_binary_path(home);
        if agents.zed
            && let Some(config_dir) =
                self.addressable(true, "Zed", zed_config_path(home))
        {
            let ip = zed_instructions_path(home);
            let cp = crate::install::engine::append_path(
                &config_dir,
                "settings.json",
            );
            let skills_dir = append_path(home, ".agents/skills");
            self.uninstall_agent_mcp_instr_path(
                "Zed",
                &cp,
                Some(std::path::Path::new(&ip)),
                dry_run,
                |binary, path| {
                    client_config::remove_zed_mcp_owned_path(binary, path)
                },
            );
            self.uninstall_agent_skill("Zed", &skills_dir, dry_run);
        }
        if agents.kilocode {
            let cp = append_path(home, ".config/kilo/kilo.jsonc");
            let ip =
                append_path(home, ".config/kilo/rules/codebase-memory-mcp.md");
            let ap = append_path(home, ".config/kilo/agents/codebase-memory.md");
            let (legacy_cp, legacy_ip) = kilo_legacy_paths(home);
            let before = Before::read(
                self.uninstall_errors,
                [&cp, &ip, &legacy_cp, &legacy_ip],
            );
            if !dry_run {
                if client_config::remove_kilo_mcp_owned(&installed_binary, &cp)
                    != AgentEdit::Ok
                {
                    self.record_error(true, "KiloCode", "mcp_uninstall", &cp);
                }
                if json_like_remove_string(&cp, "instructions", &ip) != 0 {
                    self.record_error(
                        true,
                        "KiloCode",
                        "instruction_reference_uninstall",
                        &cp,
                    );
                }
                if client_config::remove_instructions_path(&ip) != AgentEdit::Ok
                {
                    self.record_error(
                        true,
                        "KiloCode",
                        "instructions_uninstall",
                        &ip,
                    );
                }
                if file_exists(&legacy_cp)
                    && client_config::remove_editor_mcp_owned_path(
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
                    && client_config::remove_instructions_path(&legacy_ip)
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
            // Taken here, so a profile that cannot be removed below does not
            // count against this step.
            let line = before.line(
                self.uninstall_errors,
                dry_run,
                "MCP config + instruction reference",
            );
            self.uninstall_tiered_agent_profiles(
                ProfileSet {
                    label: "KiloCode",
                    verify_path: ap.as_ref(),
                    binary_path: None,
                    legacy_verify_content: Some(legacy_verify_agent_content(
                        LegacyVerifyAgent::Kilo,
                    )),
                    dialect: GraphDialect::Kilo,
                    force_handoff: false,
                },
                dry_run,
            );
            say!(self, "KiloCode: {}", line);
        }
        if agents.vscode {
            let code_user = vscode_user_dir(home);
            let cp = append_path(&code_user, "mcp.json");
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
            let cp = append_path(home, ".cursor/mcp.json");
            let skills_dir = append_path(home, ".cursor/skills");
            let ap = append_path(home, ".cursor/agents/codebase-memory.md");
            self.uninstall_agent_mcp_instr(
                "Cursor",
                &cp,
                None,
                dry_run,
                |binary, path| {
                    client_config::remove_editor_mcp_owned_path(binary, path)
                },
            );
            self.uninstall_agent_skill("Cursor", &skills_dir, dry_run);
            self.uninstall_tiered_agent_profiles(
                ProfileSet {
                    label: "Cursor",
                    verify_path: ap.as_ref(),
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
            let cp = append_path(home, ".codeium/windsurf/mcp_config.json");
            let ip =
                append_path(home, ".codeium/windsurf/memories/global_rules.md");
            self.uninstall_agent_mcp_instr(
                "Windsurf",
                &cp,
                Some(&ip),
                dry_run,
                |binary, path| {
                    client_config::remove_editor_mcp_owned_path(binary, path)
                },
            );
        }
        if agents.openclaw
            && let Some(cp) = openclaw_config_file(home)
        {
            let workspace = openclaw_workspace_dir(home, &cp);
            self.uninstall_agent_mcp_instr_path(
                "OpenClaw",
                &cp,
                None,
                dry_run,
                |binary, path| {
                    client_config::remove_openclaw_mcp_owned_path(binary, path)
                },
            );
            let before = Before::read(self.uninstall_errors, [&cp]);
            if !dry_run
                && client_config::remove_openclaw_compaction(&cp)
                    != AgentEdit::Ok
            {
                self.record_error(true, "OpenClaw", "compaction_uninstall", &cp);
            }
            let compaction = before.line(
                self.uninstall_errors,
                dry_run,
                "compaction augmentation",
            );
            if let Some(workspace) = workspace {
                let agents_path =
                    crate::install::engine::append_path(&workspace, "AGENTS.md");
                let tools_path =
                    crate::install::engine::append_path(&workspace, "TOOLS.md");
                let before = Before::read(
                    self.uninstall_errors,
                    [&agents_path, &tools_path],
                );
                if !dry_run {
                    if client_config::remove_instructions_path(&agents_path)
                        != AgentEdit::Ok
                    {
                        self.record_error(
                            true,
                            "OpenClaw",
                            "instructions_uninstall",
                            &agents_path,
                        );
                    }
                    if client_config::remove_instructions_path(&tools_path)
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
                    "  {}",
                    before.line(
                        self.uninstall_errors,
                        dry_run,
                        "workspace instructions"
                    )
                );
                say!(self, "  {compaction}");
            } else {
                say!(self, "  {compaction}; workspace instructions unresolved");
            }
        }
        if agents.kiro
            && let Some(kiro_home) =
                self.addressable(true, "Kiro", kiro_config_path(home))
        {
            let cp = crate::install::engine::append_path(
                &kiro_home,
                "settings/mcp.json",
            );
            let ip = crate::install::engine::append_path(
                &kiro_home,
                "steering/codebase-memory.md",
            );
            let skills_dir =
                crate::install::engine::append_path(&kiro_home, "skills");
            let ap = crate::install::engine::append_path(
                &kiro_home,
                "agents/codebase-memory.json",
            );
            self.uninstall_agent_mcp_instr_path(
                "Kiro",
                &cp,
                Some(&ip),
                dry_run,
                |binary, path| {
                    client_config::remove_editor_mcp_owned_path(binary, path)
                },
            );
            self.uninstall_agent_skill_path("Kiro", &skills_dir, dry_run);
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
                    verify_path: ap.as_os_str(),
                    binary_path: Some(&installed_binary),
                    legacy_verify_content: legacy_agent_content.as_deref(),
                    dialect: GraphDialect::Kiro,
                    force_handoff: false,
                },
                dry_run,
            );
        }
        if agents.junie {
            let cp = append_path(home, ".junie/mcp/mcp.json");
            let skills_dir = append_path(home, ".junie/skills");
            let agent_path =
                append_path(home, ".junie/agents/codebase-memory.md");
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
                    verify_path: agent_path.as_ref(),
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
