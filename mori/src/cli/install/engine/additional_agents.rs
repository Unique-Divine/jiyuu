//! Hermes, OpenHands, Augment, Cline, Warp, Qwen Code, Copilot, Factory
//! Droid, Crush, Goose, Mistral Vibe and Grok Build: the install block.

use super::{
    DIR_MODE, Engine, ProfileSet, file_exists, prepare_config_parent, say,
};
use super::{json_like_add_unique_string, json_like_remove_string};
use crate::client_config::{
    self, AgentEdit, DEFAULT_MCP_SERVER_NAME, LegacyVerifyAgent,
    legacy_verify_agent_content,
};
use crate::clients::{
    DetectedAgents, GraphDialect, cline_data_path, cline_root_dir,
    copilot_config_path, crush_config_file, goose_config_dir, grok_config_path,
    hermes_config_path, qwen_config_path, vibe_config_path,
};
use crate::hooks::{self, AUGMENT_COVERAGE_SCRIPT, AUGMENT_SESSION_SCRIPT};
use crate::install::engine::append_path;

#[path = "additional_agents_uninstall.rs"]
mod uninstall;

fn profiles<'a>(
    label: &'a str,
    verify_path: &'a (impl AsRef<std::ffi::OsStr> + ?Sized),
    binary_path: Option<&'a str>,
    legacy: Option<LegacyVerifyAgent>,
    dialect: GraphDialect,
) -> ProfileSet<'a> {
    profiles_path(label, verify_path.as_ref(), binary_path, legacy, dialect)
}

fn profiles_path<'a>(
    label: &'a str,
    verify_path: &'a std::ffi::OsStr,
    binary_path: Option<&'a str>,
    legacy: Option<LegacyVerifyAgent>,
    dialect: GraphDialect,
) -> ProfileSet<'a> {
    ProfileSet {
        label,
        verify_path,
        binary_path,
        legacy_verify_content: legacy.map(legacy_verify_agent_content),
        dialect,
        force_handoff: false,
    }
}

/// `cbm_filename_has_suffix`.
fn filename_has_suffix(
    name: &(impl AsRef<std::ffi::OsStr> + ?Sized),
    suffix: &str,
) -> bool {
    name.as_ref()
        .as_encoded_bytes()
        .ends_with(suffix.as_bytes())
}

impl Engine<'_> {
    /// `install_copilot_durable_context`.
    pub(in crate::install) fn install_copilot_durable_context(
        &mut self,
        home: &std::path::Path,
        binary_path: &str,
        force: bool,
        dry_run: bool,
    ) {
        let Some(config_dir) =
            self.addressable(false, "Copilot", copilot_config_path(home))
        else {
            return;
        };
        let hooks_dir =
            crate::install::engine::append_path(&config_dir, "hooks");
        let hook_path = crate::install::engine::append_path(
            &config_dir,
            "hooks/codebase-memory-mcp.json",
        );
        let skills_dir =
            crate::install::engine::append_path(&config_dir, "skills");
        let agent_path = crate::install::engine::append_path(
            &config_dir,
            "agents/codebase-memory.agent.md",
        );
        self.install_agent_skill_path("Copilot", &skills_dir, force, dry_run);
        self.install_tiered_agent_profiles(
            profiles_path(
                "Copilot",
                agent_path.as_os_str(),
                Some(binary_path),
                Some(LegacyVerifyAgent::Copilot),
                GraphDialect::Copilot,
            ),
            dry_run,
        );
        if self.planning() {
            self.plan_record("Copilot", "hook", &hook_path);
            return;
        }
        if !self.hooks {
            if !dry_run
                && std::fs::metadata(&hook_path).is_ok()
                && client_config::remove_copilot_hooks_path(
                    &hook_path,
                    binary_path,
                ) != AgentEdit::Ok
            {
                self.record_error(false, "Copilot", "hook_disable", &hook_path);
            }
            self.print_hooks_skipped();
            return;
        }
        let mut hook_ok = true;
        if !dry_run
            && (!client_config::mkdirp_path(hooks_dir.as_os_str(), DIR_MODE)
                || client_config::upsert_copilot_hooks_path(
                    binary_path,
                    &hook_path,
                ) != AgentEdit::Ok)
        {
            hook_ok = false;
            self.record_error(
                false,
                "Copilot",
                "lifecycle_hook_install",
                &hook_path,
            );
        }
        if hook_ok {
            say!(
                self,
                "  hooks: SessionStart + SubagentStart + PostToolUse searches (dynamic graph \
                 context)"
            );
        }
    }

    /// `openhands_update_profile_refs`: add or remove our server name in the
    /// `mcp_server_refs` of every existing OpenHands agent profile.
    pub(in crate::install) fn openhands_update_profile_refs(
        &mut self,
        profiles_dir: &std::path::Path,
        installing: bool,
        dry_run: bool,
    ) {
        let Ok(entries) = std::fs::read_dir(profiles_dir) else {
            return;
        };
        // OS directory order, as the C reads it.
        for entry in entries.map_while(Result::ok) {
            // The C matched the suffix on the raw name.
            let name = entry.file_name();
            if !filename_has_suffix(&name, ".json") {
                continue;
            }
            let mut profile_path = profiles_dir.as_os_str().to_owned();
            profile_path.push("/");
            profile_path.push(&name);
            let profile_path = std::path::PathBuf::from(profile_path);
            if !std::fs::metadata(&profile_path)
                .is_ok_and(|state| state.is_file())
                || dry_run
            {
                continue;
            }
            let result = if installing {
                json_like_add_unique_string(
                    &profile_path,
                    "mcp_server_refs",
                    DEFAULT_MCP_SERVER_NAME,
                )
            } else {
                json_like_remove_string(
                    &profile_path,
                    "mcp_server_refs",
                    DEFAULT_MCP_SERVER_NAME,
                )
            };
            if result != 0 {
                self.record_error(
                    !installing,
                    "OpenHands",
                    if installing {
                        "profile_refs_install"
                    } else {
                        "profile_refs_uninstall"
                    },
                    &profile_path,
                );
            }
        }
    }

    /// `install_additional_agent_configs`.
    pub(in crate::install) fn install_additional_agent_configs(
        &mut self,
        agents: &DetectedAgents,
        home: &std::path::Path,
        binary_path: &str,
        force: bool,
        dry_run: bool,
    ) {
        if agents.hermes {
            self.install_hermes(home, binary_path, force, dry_run);
        }
        if agents.openhands {
            self.install_openhands(home, binary_path, force, dry_run);
        }
        if agents.augment {
            self.install_augment(home, binary_path, dry_run);
        }
        if agents.cline
            && let Some(cline_data) =
                self.addressable(false, "Cline", cline_data_path(home))
        {
            let cline_root = cline_root_dir(home);
            let cli_cp = append_path(&cline_root, "mcp.json");
            let ide_cp = crate::install::engine::append_path(
                &cline_data,
                "settings/cline_mcp_settings.json",
            );
            let ip = append_path(&cline_root, "rules/codebase-memory-mcp.md");
            let skills_dir = append_path(&cline_root, "skills");
            self.install_generic_agent_config(
                "Cline",
                binary_path,
                &cli_cp,
                Some(&ip),
                dry_run,
                |binary, path| {
                    client_config::upsert_cline_mcp_path(binary, path)
                },
            );
            self.install_generic_agent_config_path(
                "Cline IDE",
                binary_path,
                &ide_cp,
                None,
                dry_run,
                |binary, path| {
                    client_config::upsert_cline_mcp_path(binary, path)
                },
            );
            self.install_agent_skill("Cline", &skills_dir, force, dry_run);
            self.reconcile_cline_context_hooks(
                &cline_root,
                binary_path,
                dry_run,
            );
        }
        if agents.warp {
            let skills_dir = append_path(home, ".agents/skills");
            self.install_agent_skill("Warp", &skills_dir, force, dry_run);
        }
        if agents.qwen {
            self.install_qwen(home, binary_path, force, dry_run);
        }
        if agents.copilot_cli
            && let Some(config_dir) =
                self.addressable(false, "Copilot CLI", copilot_config_path(home))
        {
            let cp = crate::install::engine::append_path(
                &config_dir,
                "mcp-config.json",
            );
            let ip = crate::install::engine::append_path(
                &config_dir,
                "copilot-instructions.md",
            );
            self.install_generic_agent_config_path(
                "Copilot CLI",
                binary_path,
                &cp,
                Some(&ip),
                dry_run,
                |binary, path| {
                    client_config::upsert_copilot_mcp_path(binary, path)
                },
            );
        }
        if agents.vscode || agents.copilot_cli {
            self.install_copilot_durable_context(
                home,
                binary_path,
                force,
                dry_run,
            );
        }
        if agents.factory_droid {
            self.install_factory_droid(home, binary_path, force, dry_run);
        }
        if agents.crush
            && let Some(cp) =
                self.addressable(false, "Crush", crush_config_file(home))
        {
            let ip = append_path(home, ".config/crush/codebase-memory.md");
            self.install_generic_agent_config_path(
                "Crush",
                binary_path,
                &cp,
                None,
                dry_run,
                |binary, path| {
                    client_config::upsert_crush_mcp_path(binary, path)
                },
            );
            if self.planning() {
                self.plan_record("Crush", "instructions", &ip);
            } else {
                if !dry_run {
                    if client_config::upsert_instructions_path(
                        &ip,
                        client_config::CRUSH_CONTEXT,
                    ) != AgentEdit::Ok
                    {
                        self.record_error(
                            false,
                            "Crush",
                            "task_context_install",
                            &ip,
                        );
                    }
                    if client_config::upsert_crush_context_path(&cp, &ip)
                        != AgentEdit::Ok
                    {
                        self.record_error(
                            false,
                            "Crush",
                            "context_reference_install",
                            &cp,
                        );
                    }
                }
                say!(
                    self,
                    "  task context: {ip}",
                    ip = crate::install::engine::shown(&ip)
                );
            }
        }
        if agents.goose {
            let config_dir = goose_config_dir(home);
            let cp = append_path(&config_dir, "config.yaml");
            let ip = append_path(home, ".config/goose/.goosehints");
            self.install_generic_agent_config(
                "Goose",
                binary_path,
                &cp,
                Some(&ip),
                dry_run,
                client_config::upsert_goose_mcp,
            );
        }
        if agents.mistral_vibe
            && let Some(config_dir) =
                self.addressable(false, "Mistral Vibe", vibe_config_path(home))
        {
            let cp =
                crate::install::engine::append_path(&config_dir, "config.toml");
            let ip =
                crate::install::engine::append_path(&config_dir, "AGENTS.md");
            let skills_dir =
                crate::install::engine::append_path(&config_dir, "skills");
            let ap = crate::install::engine::append_path(
                &config_dir,
                "agents/codebase-memory.toml",
            );
            let prompt_path = crate::install::engine::append_path(
                &config_dir,
                "prompts/codebase-memory.md",
            );
            self.install_generic_agent_config_path(
                "Mistral Vibe",
                binary_path,
                &cp,
                Some(&ip),
                dry_run,
                client_config::upsert_vibe_mcp_path,
            );
            self.install_agent_skill_path(
                "Mistral Vibe",
                &skills_dir,
                force,
                dry_run,
            );
            self.install_tiered_agent_profiles(
                profiles_path(
                    "Mistral Vibe",
                    ap.as_os_str(),
                    Some(binary_path),
                    Some(LegacyVerifyAgent::Vibe),
                    GraphDialect::Vibe,
                ),
                dry_run,
            );
            self.install_tiered_profile_prompts_path(
                "Mistral Vibe",
                &prompt_path,
                GraphDialect::Vibe,
                Some(legacy_verify_agent_content(LegacyVerifyAgent::VibePrompt)),
                dry_run,
            );
        }
        if agents.grok
            && let Some(config_dir) =
                self.addressable(false, "Grok Build", grok_config_path(home))
        {
            let cp =
                crate::install::engine::append_path(&config_dir, "config.toml");
            let ip = crate::install::engine::append_path(
                &config_dir,
                "rules/codebase-memory.md",
            );
            let skills_dir =
                crate::install::engine::append_path(&config_dir, "skills");
            let ap = crate::install::engine::append_path(
                &config_dir,
                "agents/codebase-memory.md",
            );
            self.install_generic_agent_config_path(
                "Grok Build",
                binary_path,
                &cp,
                Some(&ip),
                dry_run,
                client_config::upsert_grok_mcp_path,
            );
            self.install_agent_skill_path(
                "Grok Build",
                &skills_dir,
                force,
                dry_run,
            );
            self.install_tiered_agent_profiles(
                profiles_path(
                    "Grok Build",
                    ap.as_os_str(),
                    Some(binary_path),
                    None,
                    GraphDialect::Grok,
                ),
                dry_run,
            );
            // Grok discards the stdout of its passive hook events, so a
            // context hook would run for nothing.
            if !self.planning() {
                say!(
                    self,
                    "  hooks: withheld (Grok passive hook events discard stdout; no context \
                     contract)"
                );
            }
        }
    }

    fn install_hermes(
        &mut self,
        home: &std::path::Path,
        binary_path: &str,
        force: bool,
        dry_run: bool,
    ) {
        let Some(hermes_home) =
            self.addressable(false, "Hermes", hermes_config_path(home))
        else {
            return;
        };
        let cp =
            crate::install::engine::append_path(&hermes_home, "config.yaml");
        let skills_dir =
            crate::install::engine::append_path(&hermes_home, "skills");
        self.install_generic_agent_config_path(
            "Hermes",
            binary_path,
            &cp,
            None,
            dry_run,
            client_config::upsert_hermes_mcp_path,
        );
        self.install_agent_skill_path("Hermes", &skills_dir, force, dry_run);
        if self.planning() {
            self.plan_record("Hermes", "hook", &cp);
            return;
        }
        let mut hook_result = Ok(hooks::Ownership::Owned);
        if !dry_run {
            hook_result = if !self.hooks {
                hooks::remove_hermes_context_hook_path(&cp, binary_path)
            } else if crate::install::engine::prepare_config_parent_os(
                cp.as_os_str(),
            ) {
                hooks::upsert_hermes_context_hook_path(&cp, binary_path)
            } else {
                Err(hooks::HookError)
            };
        }
        match hook_result {
            Ok(hooks::Ownership::Foreign) => {
                self.record_error(false, "Hermes", "pre_llm_hook_foreign", &cp)
            }
            Err(_) => {
                let op = if self.hooks {
                    "pre_llm_hook_install"
                } else {
                    "hook_disable"
                };
                self.record_error(false, "Hermes", op, &cp);
            }
            Ok(hooks::Ownership::Owned) if !self.hooks => {
                self.print_hooks_skipped()
            }
            Ok(hooks::Ownership::Owned) => {
                say!(
                    self,
                    "  hook: {} (pre_llm_call)",
                    crate::install::engine::shown(&cp)
                )
            }
        }
    }

    fn install_openhands(
        &mut self,
        home: &std::path::Path,
        binary_path: &str,
        force: bool,
        dry_run: bool,
    ) {
        let cp = append_path(home, ".openhands/mcp.json");
        let skills_dir = append_path(home, ".agents/skills");
        let settings_path = append_path(home, ".openhands/settings.json");
        let profiles_dir = append_path(home, ".openhands/agent-profiles");
        self.install_generic_agent_config(
            "OpenHands",
            binary_path,
            &cp,
            None,
            dry_run,
            |binary, path| client_config::install_editor_mcp_path(binary, path),
        );
        self.install_agent_skill("OpenHands", &skills_dir, force, dry_run);
        // OpenHands loads a server only from settings.json `mcp_config`, and
        // only for agent profiles that reference it.
        if self.planning() {
            self.plan_record("OpenHands", "mcp_config", &settings_path);
            return;
        }
        if !dry_run
            && (!prepare_config_parent(&settings_path)
                || client_config::upsert_openhands_settings_mcp(
                    binary_path,
                    &settings_path,
                ) != AgentEdit::Ok)
        {
            self.record_error(
                false,
                "OpenHands",
                "settings_mcp_install",
                &settings_path,
            );
        }
        say!(
            self,
            "  settings mcp_config: {settings_path}",
            settings_path = crate::install::engine::shown(&settings_path)
        );
        self.openhands_update_profile_refs(&profiles_dir, true, dry_run);
    }

    fn install_augment(
        &mut self,
        home: &std::path::Path,
        binary_path: &str,
        dry_run: bool,
    ) {
        const LABEL: &str = "Augment/Auggie";
        let cp = append_path(home, ".augment/settings.json");
        let ip = append_path(home, ".augment/rules/codebase-memory.md");
        let ap = append_path(home, ".augment/agents/codebase-memory.md");
        let session_hp = append_path(
            home,
            &format!(".augment/hooks/{AUGMENT_SESSION_SCRIPT}"),
        );
        let coverage_hp = append_path(
            home,
            &format!(".augment/hooks/{AUGMENT_COVERAGE_SCRIPT}"),
        );
        self.install_generic_agent_config(
            LABEL,
            binary_path,
            &cp,
            Some(&ip),
            dry_run,
            |binary, path| client_config::install_editor_mcp_path(binary, path),
        );
        self.install_tiered_agent_profiles(
            profiles(
                LABEL,
                &ap,
                Some(binary_path),
                Some(LegacyVerifyAgent::Augment),
                GraphDialect::Augment,
            ),
            dry_run,
        );
        if self.planning() {
            self.plan_record(LABEL, "hook", &cp);
            self.plan_record(LABEL, "hook", &session_hp);
            self.plan_record(LABEL, "hook", &coverage_hp);
            return;
        }
        let mut hook_ok = true;
        if !dry_run {
            if !self.hooks {
                let session_result =
                    hooks::remove_augment_session_hook(&cp, &session_hp);
                let coverage_result =
                    hooks::remove_augment_coverage_hook(&cp, &coverage_hp);
                hook_ok = session_result.is_ok() && coverage_result.is_ok();
                self.remove_augment_owned_hook_scripts(
                    binary_path,
                    &session_hp,
                    &coverage_hp,
                    false,
                );
            } else if !hooks::install_augment_session_script(
                binary_path,
                &session_hp,
            ) {
                hook_ok = false;
                self.record_error(
                    false,
                    LABEL,
                    "session_script_install",
                    &session_hp,
                );
            } else if hooks::upsert_augment_session_hook(&cp, &session_hp)
                .is_err()
            {
                hook_ok = false;
                self.record_error(false, LABEL, "session_hook_install", &cp);
            }
            if self.hooks {
                if !hooks::install_augment_coverage_script(
                    binary_path,
                    &coverage_hp,
                ) {
                    hook_ok = false;
                    self.record_error(
                        false,
                        LABEL,
                        "coverage_script_install",
                        &coverage_hp,
                    );
                } else if hooks::upsert_augment_coverage_hook(&cp, &coverage_hp)
                    .is_err()
                {
                    hook_ok = false;
                    self.record_error(
                        false,
                        LABEL,
                        "coverage_hook_install",
                        &cp,
                    );
                }
            }
        }
        if !hook_ok && !self.hooks {
            self.record_error(false, LABEL, "hook_disable", &cp);
        } else if !self.hooks {
            self.print_hooks_skipped();
        } else if hook_ok {
            say!(self, "  hooks: SessionStart + PostToolUse view coverage");
        }
    }

    fn install_qwen(
        &mut self,
        home: &std::path::Path,
        binary_path: &str,
        force: bool,
        dry_run: bool,
    ) {
        let Some(qwen_home) =
            self.addressable(false, "Qwen", qwen_config_path(home))
        else {
            return;
        };
        let cp =
            crate::install::engine::append_path(&qwen_home, "settings.json");
        let ip = crate::install::engine::append_path(&qwen_home, "QWEN.md");
        let skills_dir =
            crate::install::engine::append_path(&qwen_home, "skills");
        let ap = crate::install::engine::append_path(
            &qwen_home,
            "agents/codebase-memory.md",
        );
        self.install_generic_agent_config_path(
            "Qwen Code",
            binary_path,
            &cp,
            Some(&ip),
            dry_run,
            |binary, path| client_config::install_editor_mcp_path(binary, path),
        );
        self.install_agent_skill_path("Qwen Code", &skills_dir, force, dry_run);
        self.install_tiered_agent_profiles(
            profiles_path(
                "Qwen Code",
                ap.as_os_str(),
                Some(binary_path),
                Some(LegacyVerifyAgent::Qwen),
                GraphDialect::Qwen,
            ),
            dry_run,
        );
        if self.planning() {
            self.plan_record("Qwen Code", "hook", &cp);
        } else if !dry_run {
            let windows = cfg!(windows);
            let hook_result = if self.hooks {
                hooks::upsert_qwen_lifecycle_hooks_path(
                    cp.as_os_str(),
                    binary_path,
                    windows,
                )
            } else {
                hooks::remove_qwen_lifecycle_hooks_path(
                    cp.as_os_str(),
                    binary_path,
                    windows,
                )
            };
            if hook_result.is_err() {
                let op = if self.hooks {
                    "lifecycle_hook_install"
                } else {
                    "hook_disable"
                };
                self.record_error(false, "Qwen Code", op, &cp);
            } else if !self.hooks {
                self.print_hooks_skipped();
            } else {
                say!(
                    self,
                    "  hooks: SessionStart + SubagentStart + PostToolUse ReadFile"
                );
            }
        } else if !self.hooks {
            self.print_hooks_skipped();
        }
    }

    fn install_factory_droid(
        &mut self,
        home: &std::path::Path,
        binary_path: &str,
        force: bool,
        dry_run: bool,
    ) {
        let cp = append_path(home, ".factory/mcp.json");
        let ip = append_path(home, ".factory/AGENTS.md");
        let hp = append_path(home, ".factory/hooks.json");
        let ap = append_path(home, ".factory/droids/codebase-memory.md");
        let skills_dir = append_path(home, ".factory/skills");
        self.install_generic_agent_config(
            "Factory Droid",
            binary_path,
            &cp,
            Some(&ip),
            dry_run,
            client_config::upsert_factory_mcp,
        );
        self.install_agent_skill("Factory Droid", &skills_dir, force, dry_run);
        self.install_tiered_agent_profiles(
            profiles(
                "Factory Droid",
                &ap,
                Some(binary_path),
                Some(LegacyVerifyAgent::Factory),
                GraphDialect::Factory,
            ),
            dry_run,
        );
        let hook_supported = client_config::optional_hook_supported(
            Some("factory"),
            client_config::current_platform_is_windows(),
        );
        if self.planning() {
            if hook_supported {
                self.plan_record("Factory Droid", "hook", &hp);
            }
        } else if !self.hooks {
            if !dry_run
                && file_exists(&hp)
                && hooks::remove_factory_hooks(&hp, binary_path).is_err()
            {
                self.record_error(false, "Factory Droid", "hook_disable", &hp);
            }
            self.print_hooks_skipped();
        } else if !hook_supported {
            say!(
                self,
                "  hooks: withheld on Windows (vendor documents Bash only)"
            );
        } else {
            let mut hook_ok = true;
            if !dry_run && hooks::upsert_factory_hooks(&hp, binary_path).is_err()
            {
                hook_ok = false;
                self.record_error(
                    false,
                    "Factory Droid",
                    "context_hook_install",
                    &hp,
                );
            }
            if hook_ok {
                say!(self, "  hooks: SessionStart + PostToolUse Read coverage");
            }
        }
    }
}

#[cfg(test)]
#[path = "additional_agents_test.rs"]
mod tests;
