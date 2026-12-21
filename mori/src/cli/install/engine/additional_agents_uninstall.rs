//! The uninstall block of the same agents.

use super::super::shared::{Before, installed_binary_path, removed_word};
use super::super::{Engine, file_exists, say};
use super::{profiles, profiles_path};
use crate::client_config::{
    self, AgentEdit, LegacyVerifyAgent, legacy_verify_agent_content,
};
use crate::clients::{
    DetectedAgents, GraphDialect, cline_data_path, cline_root_dir,
    copilot_config_path, crush_config_file, goose_config_dir, grok_config_path,
    hermes_config_path, qwen_config_path, vibe_config_path,
};
use crate::hooks::{self, AUGMENT_COVERAGE_SCRIPT, AUGMENT_SESSION_SCRIPT};
use crate::install::engine::append_path;

impl Engine<'_> {
    /// `uninstall_copilot_durable_context`.
    pub(in crate::install) fn uninstall_copilot_durable_context(
        &mut self,
        home: &std::path::Path,
        dry_run: bool,
    ) {
        let Some(config_dir) =
            self.addressable(true, "Copilot", copilot_config_path(home))
        else {
            return;
        };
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
        let binary_path = installed_binary_path(home);
        let before = Before::read(self.uninstall_errors, [&hook_path]);
        if !dry_run
            && client_config::remove_copilot_hooks_path(&hook_path, &binary_path)
                != AgentEdit::Ok
        {
            self.record_error(
                true,
                "Copilot",
                "lifecycle_hook_uninstall",
                &hook_path,
            );
        }
        // Taken here, so a profile that cannot be removed below does not
        // count against this step.
        let line = before.line(
            self.uninstall_errors,
            dry_run,
            "SessionStart + SubagentStart hooks",
        );
        self.uninstall_agent_skill_path("Copilot", &skills_dir, dry_run);
        self.uninstall_tiered_agent_profiles(
            profiles_path(
                "Copilot",
                agent_path.as_os_str(),
                Some(&binary_path),
                Some(LegacyVerifyAgent::Copilot),
                GraphDialect::Copilot,
            ),
            dry_run,
        );
        say!(self, "  {}", line);
    }

    /// `uninstall_additional_agents`.
    pub(in crate::install) fn uninstall_additional_agents(
        &mut self,
        agents: &DetectedAgents,
        home: &std::path::Path,
        dry_run: bool,
    ) {
        let installed_binary = installed_binary_path(home);
        if agents.hermes
            && let Some(hermes_home) =
                self.addressable(true, "Hermes", hermes_config_path(home))
        {
            let cp =
                crate::install::engine::append_path(&hermes_home, "config.yaml");
            let skills_dir =
                crate::install::engine::append_path(&hermes_home, "skills");
            let binary_path = installed_binary_path(home);
            let before = Before::read(self.uninstall_errors, [&cp]);
            let hook_result = if dry_run {
                Ok(hooks::Ownership::Owned)
            } else {
                hooks::remove_hermes_context_hook_path(&cp, &binary_path)
            };
            match hook_result {
                Ok(hooks::Ownership::Foreign) => {
                    say!(self, "  hook: preserved modified pre_llm_call entry")
                }
                Err(_) => self.record_error(
                    true,
                    "Hermes",
                    "pre_llm_hook_uninstall",
                    &cp,
                ),
                Ok(hooks::Ownership::Owned) => say!(
                    self,
                    "  hook: {}",
                    before.line(
                        self.uninstall_errors,
                        dry_run,
                        "canonical pre_llm_call entry"
                    )
                ),
            }
            self.uninstall_agent_mcp_instr_path(
                "Hermes",
                &cp,
                None,
                dry_run,
                |binary, path| {
                    client_config::remove_hermes_mcp_owned_path(binary, path)
                },
            );
            self.uninstall_agent_skill_path("Hermes", &skills_dir, dry_run);
        }
        if agents.openhands {
            let cp = append_path(home, ".openhands/mcp.json");
            let skills_dir = append_path(home, ".agents/skills");
            let settings_path = append_path(home, ".openhands/settings.json");
            let profiles_dir = append_path(home, ".openhands/agent-profiles");
            self.uninstall_agent_mcp_instr(
                "OpenHands",
                &cp,
                None,
                dry_run,
                |binary, path| {
                    client_config::remove_editor_mcp_owned_path(binary, path)
                },
            );
            let removed =
                client_config::remove_skills_path(&skills_dir, dry_run);
            say!(self, "  {removed} skill(s) {}", removed_word(dry_run));
            if !dry_run
                && client_config::remove_openhands_settings_mcp(&settings_path)
                    != AgentEdit::Ok
            {
                self.record_error(
                    true,
                    "OpenHands",
                    "settings_mcp_uninstall",
                    &settings_path,
                );
            }
            self.openhands_update_profile_refs(&profiles_dir, false, dry_run);
        }
        if agents.augment {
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
            // The scripts are matched against a rebuild from the exact path
            // the install embedded.
            let binary_path = installed_binary_path(home);
            self.uninstall_agent_mcp_instr(
                LABEL,
                &cp,
                Some(&ip),
                dry_run,
                |binary, path| {
                    client_config::remove_editor_mcp_owned_path(binary, path)
                },
            );
            self.uninstall_tiered_agent_profiles(
                profiles(
                    LABEL,
                    &ap,
                    Some(&binary_path),
                    Some(LegacyVerifyAgent::Augment),
                    GraphDialect::Augment,
                ),
                dry_run,
            );
            let before = Before::read(
                self.uninstall_errors,
                [&cp, &session_hp, &coverage_hp],
            );
            if !dry_run {
                if hooks::remove_augment_session_hook(&cp, &session_hp).is_err()
                {
                    self.record_error(
                        true,
                        LABEL,
                        "session_hook_uninstall",
                        &cp,
                    );
                }
                if hooks::remove_augment_coverage_hook(&cp, &coverage_hp)
                    .is_err()
                {
                    self.record_error(
                        true,
                        LABEL,
                        "coverage_hook_uninstall",
                        &cp,
                    );
                }
                self.remove_augment_owned_hook_scripts(
                    &binary_path,
                    &session_hp,
                    &coverage_hp,
                    true,
                );
            }
            say!(
                self,
                "  {}",
                before.line(
                    self.uninstall_errors,
                    dry_run,
                    "SessionStart + PostToolUse hooks"
                )
            );
        }
        if agents.cline
            && let Some(cline_data) =
                self.addressable(true, "Cline", cline_data_path(home))
        {
            let cline_root = cline_root_dir(home);
            let cli_cp = append_path(&cline_root, "mcp.json");
            let ide_cp = crate::install::engine::append_path(
                &cline_data,
                "settings/cline_mcp_settings.json",
            );
            let ip = append_path(&cline_root, "rules/codebase-memory-mcp.md");
            let skills_dir = append_path(&cline_root, "skills");
            self.uninstall_agent_mcp_instr(
                "Cline",
                &cli_cp,
                Some(&ip),
                dry_run,
                |binary, path| {
                    client_config::remove_cline_mcp_owned_path(binary, path)
                },
            );
            self.uninstall_agent_mcp_instr_path(
                "Cline IDE",
                &ide_cp,
                None,
                dry_run,
                |binary, path| {
                    client_config::remove_cline_mcp_owned_path(binary, path)
                },
            );
            self.uninstall_agent_skill("Cline", &skills_dir, dry_run);
            self.remove_cline_context_hooks(
                &cline_root,
                &installed_binary,
                dry_run,
                true,
            );
        }
        if agents.warp {
            let skills_dir = append_path(home, ".agents/skills");
            self.uninstall_agent_skill("Warp", &skills_dir, dry_run);
        }
        if agents.qwen
            && let Some(qwen_home) =
                self.addressable(true, "Qwen", qwen_config_path(home))
        {
            let cp =
                crate::install::engine::append_path(&qwen_home, "settings.json");
            let ip = crate::install::engine::append_path(&qwen_home, "QWEN.md");
            let skills_dir =
                crate::install::engine::append_path(&qwen_home, "skills");
            let ap = crate::install::engine::append_path(
                &qwen_home,
                "agents/codebase-memory.md",
            );
            self.uninstall_agent_mcp_instr_path(
                "Qwen Code",
                &cp,
                Some(&ip),
                dry_run,
                |binary, path| {
                    client_config::remove_editor_mcp_owned_path(binary, path)
                },
            );
            if !dry_run
                && hooks::remove_qwen_lifecycle_hooks_path(
                    cp.as_os_str(),
                    &installed_binary,
                    cfg!(windows),
                )
                .is_err()
            {
                self.record_error(
                    true,
                    "Qwen Code",
                    "lifecycle_hook_uninstall",
                    &cp,
                );
            }
            self.uninstall_agent_skill_path("Qwen Code", &skills_dir, dry_run);
            self.uninstall_tiered_agent_profiles(
                profiles_path(
                    "Qwen Code",
                    ap.as_os_str(),
                    None,
                    Some(LegacyVerifyAgent::Qwen),
                    GraphDialect::Qwen,
                ),
                dry_run,
            );
        }
        if agents.copilot_cli
            && let Some(config_dir) =
                self.addressable(true, "Copilot CLI", copilot_config_path(home))
        {
            let cp = crate::install::engine::append_path(
                &config_dir,
                "mcp-config.json",
            );
            let ip = crate::install::engine::append_path(
                &config_dir,
                "copilot-instructions.md",
            );
            self.uninstall_agent_mcp_instr_path(
                "Copilot CLI",
                &cp,
                Some(&ip),
                dry_run,
                |binary, path| {
                    client_config::remove_copilot_mcp_owned_path(binary, path)
                },
            );
        }
        if agents.vscode || agents.copilot_cli {
            self.uninstall_copilot_durable_context(home, dry_run);
        }
        if agents.factory_droid {
            let cp = append_path(home, ".factory/mcp.json");
            let ip = append_path(home, ".factory/AGENTS.md");
            let hp = append_path(home, ".factory/hooks.json");
            let ap = append_path(home, ".factory/droids/codebase-memory.md");
            let skills_dir = append_path(home, ".factory/skills");
            self.uninstall_agent_mcp_instr(
                "Factory Droid",
                &cp,
                Some(&ip),
                dry_run,
                client_config::remove_factory_mcp_owned,
            );
            let before = Before::read(self.uninstall_errors, [&hp]);
            if !dry_run
                && hooks::remove_factory_hooks(&hp, &installed_binary).is_err()
            {
                self.record_error(
                    true,
                    "Factory Droid",
                    "context_hook_uninstall",
                    &hp,
                );
            }
            // Taken here, so a profile that cannot be removed below does not
            // count against this step.
            let line = before.line(
                self.uninstall_errors,
                dry_run,
                "SessionStart + PostToolUse hooks",
            );
            self.uninstall_agent_skill("Factory Droid", &skills_dir, dry_run);
            self.uninstall_tiered_agent_profiles(
                profiles(
                    "Factory Droid",
                    &ap,
                    None,
                    Some(LegacyVerifyAgent::Factory),
                    GraphDialect::Factory,
                ),
                dry_run,
            );
            say!(self, "  {}", line);
        }
        if agents.crush
            && let Some(cp) =
                self.addressable(true, "Crush", crush_config_file(home))
        {
            let ip = append_path(home, ".config/crush/codebase-memory.md");
            if !dry_run
                && client_config::remove_crush_context_path(&cp, &ip)
                    != AgentEdit::Ok
            {
                self.record_error(
                    true,
                    "Crush",
                    "context_reference_uninstall",
                    &cp,
                );
            }
            self.uninstall_agent_mcp_instr_path(
                "Crush",
                &cp,
                Some(std::path::Path::new(&ip)),
                dry_run,
                |binary, path| {
                    client_config::remove_crush_mcp_owned_path(binary, path)
                },
            );
            let legacy_ip = append_path(home, ".config/crush/CRUSH.md");
            if !dry_run
                && file_exists(&legacy_ip)
                && client_config::remove_instructions_path(&legacy_ip)
                    != AgentEdit::Ok
            {
                self.record_error(
                    true,
                    "Crush",
                    "legacy_context_uninstall",
                    &legacy_ip,
                );
            }
        }
        if agents.goose {
            let config_dir = goose_config_dir(home);
            let cp = append_path(&config_dir, "config.yaml");
            let ip = append_path(home, ".config/goose/.goosehints");
            self.uninstall_agent_mcp_instr(
                "Goose",
                &cp,
                Some(&ip),
                dry_run,
                client_config::remove_goose_mcp_owned,
            );
        }
        if agents.mistral_vibe
            && let Some(config_dir) =
                self.addressable(true, "Mistral Vibe", vibe_config_path(home))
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
            self.uninstall_agent_mcp_instr_path(
                "Mistral Vibe",
                &cp,
                Some(&ip),
                dry_run,
                |binary, path| {
                    client_config::remove_vibe_mcp_owned_path(binary, path)
                },
            );
            self.uninstall_agent_skill_path(
                "Mistral Vibe",
                &skills_dir,
                dry_run,
            );
            self.uninstall_tiered_agent_profiles(
                profiles_path(
                    "Mistral Vibe",
                    ap.as_os_str(),
                    None,
                    Some(LegacyVerifyAgent::Vibe),
                    GraphDialect::Vibe,
                ),
                dry_run,
            );
            self.uninstall_tiered_profile_prompts_path(
                "Mistral Vibe",
                &prompt_path,
                GraphDialect::Vibe,
                Some(legacy_verify_agent_content(LegacyVerifyAgent::VibePrompt)),
                dry_run,
            );
        }
        if agents.grok
            && let Some(config_dir) =
                self.addressable(true, "Grok Build", grok_config_path(home))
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
            self.uninstall_agent_mcp_instr_path(
                "Grok Build",
                &cp,
                Some(&ip),
                dry_run,
                |binary, path| {
                    client_config::remove_grok_mcp_owned_path(binary, path)
                },
            );
            self.uninstall_agent_skill_path("Grok Build", &skills_dir, dry_run);
            self.uninstall_tiered_agent_profiles(
                profiles_path(
                    "Grok Build",
                    ap.as_os_str(),
                    None,
                    None,
                    GraphDialect::Grok,
                ),
                dry_run,
            );
        }
    }
}
