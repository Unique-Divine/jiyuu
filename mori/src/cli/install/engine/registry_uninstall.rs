//! Uninstall of the registry clients: the MCP entry by profile, then each
//! client's durable context.

use super::{RegistryContext, profile_set, profile_set_path, resolve_path};
use crate::client_config::{AgentEdit, LegacyVerifyAgent};
use crate::clients::{
    AgentClientId, CAP_MCP, GraphDialect, agent_client_at,
    agent_client_cleanup_candidate, agent_client_count,
};
use crate::hooks;
use crate::install::engine::append_path;
use crate::install::engine::shared::{Before, installed_binary_path};
use crate::install::engine::{Engine, say};

impl Engine<'_> {
    /// `uninstall_qoder_durable_context`.
    fn uninstall_qoder_durable_context(
        &mut self,
        home: &std::path::Path,
        binary_path: &str,
        settings_path: &std::path::Path,
        config_resolved: bool,
        dry_run: bool,
    ) {
        let skills_dir = append_path(home, ".qoder/skills");
        let agent_path = append_path(home, ".qoder/agents/codebase-memory.md");
        let mut cleanup_ok = true;
        if !dry_run
            && config_resolved
            && hooks::remove_qoder_context_hook(settings_path, binary_path)
                .is_err()
        {
            cleanup_ok = false;
            self.record_error(
                true,
                "Qoder CLI",
                "context_hook_uninstall",
                settings_path,
            );
        }
        let hook_status = if !config_resolved {
            "skipped because the settings path was unresolved"
        } else if dry_run {
            "canonical lifecycle/read cleanup planned"
        } else if cleanup_ok {
            "canonical lifecycle/read cleanup complete; modified or foreign entries preserved"
        } else {
            "canonical lifecycle/read cleanup failed"
        };
        say!(self, "  hook: {hook_status}");
        self.uninstall_agent_skill("Qoder CLI", &skills_dir, dry_run);
        self.uninstall_tiered_agent_profiles(
            profile_set(
                "Qoder CLI",
                &agent_path,
                Some(binary_path),
                LegacyVerifyAgent::Qoder,
                GraphDialect::Qoder,
            ),
            dry_run,
        );
    }

    /// `uninstall_gitlab_durable_context`.
    fn uninstall_gitlab_durable_context(
        &mut self,
        registry: &RegistryContext,
        binary_path: &str,
        dry_run: bool,
    ) {
        let Some(hooks_path) = registry.gitlab_hooks_path() else {
            self.record_error(
                true,
                "GitLab Duo CLI",
                "hook_resolve",
                "hooks.json",
            );
            return;
        };
        let before = Before::read(self.uninstall_errors, [&hooks_path]);
        if !dry_run
            && hooks::remove_gitlab_session_hook(&hooks_path, binary_path)
                .is_err()
        {
            self.record_error(
                true,
                "GitLab Duo CLI",
                "session_hook_uninstall",
                &hooks_path,
            );
        }
        say!(
            self,
            "  hook: {}",
            before.line(
                self.uninstall_errors,
                dry_run,
                "canonical SessionStart entry"
            )
        );
    }

    /// `uninstall_devin_durable_context`.
    fn uninstall_devin_durable_context(
        &mut self,
        registry: &RegistryContext,
        binary_path: &str,
        config_path: &std::path::Path,
        config_resolved: bool,
        dry_run: bool,
    ) {
        let Some(devin_dir) = registry.devin_user_dir() else {
            self.record_error(
                true,
                "Devin CLI / Local",
                "context_resolve",
                "devin",
            );
            return;
        };
        let instructions_path = append_path(&devin_dir, "AGENTS.md");
        let skills_dir = append_path(&devin_dir, "skills");
        let mut cleanup_ok = true;
        if !dry_run
            && config_resolved
            && hooks::remove_devin_context_hooks(config_path, binary_path)
                .is_err()
        {
            cleanup_ok = false;
            self.record_error(
                true,
                "Devin CLI / Local",
                "lifecycle_hook_uninstall",
                config_path,
            );
        }
        let hook_status = if !config_resolved {
            "skipped because the config path was unresolved"
        } else if dry_run {
            "canonical lifecycle cleanup planned"
        } else if cleanup_ok {
            "canonical lifecycle cleanup complete; modified or foreign entries preserved"
        } else {
            "canonical lifecycle cleanup failed"
        };
        say!(self, "  hooks: {hook_status}");
        self.uninstall_managed_agent_instructions(
            "Devin CLI / Local",
            &instructions_path,
            dry_run,
        );
        self.uninstall_agent_skill("Devin CLI / Local", &skills_dir, dry_run);
    }

    /// `uninstall_pi_durable_context`.
    fn uninstall_pi_durable_context(
        &mut self,
        home: &std::path::Path,
        dry_run: bool,
    ) {
        let instructions_path = append_path(home, ".pi/agent/AGENTS.md");
        let skills_dir = append_path(home, ".pi/agent/skills");
        // The C spells these steps out; they are the shared step exactly.
        self.uninstall_managed_agent_instructions(
            "Pi",
            &instructions_path,
            dry_run,
        );
        self.uninstall_agent_skill("Pi", &skills_dir, dry_run);
        let extension_path = append_path(home, ".pi/agent/extensions/cbmem.ts");
        self.uninstall_generated_client_extension(
            "Pi",
            &extension_path,
            dry_run,
        );
    }

    /// `uninstall_kimi_durable_context`.
    fn uninstall_kimi_durable_context(
        &mut self,
        registry: &RegistryContext,
        dry_run: bool,
    ) {
        let kimi_home = std::path::PathBuf::from(registry.kimi_home());
        let instructions_path =
            crate::install::engine::append_path(&kimi_home, "AGENTS.md");
        let skills_dir =
            crate::install::engine::append_path(&kimi_home, "skills");
        let config_path =
            crate::install::engine::append_path(&kimi_home, "config.toml");
        let before = Before::read(self.uninstall_errors, [&config_path]);
        if !dry_run
            && hooks::remove_kimi_context_hook_path(&config_path).is_err()
        {
            self.record_error(
                true,
                "Kimi Code CLI",
                "prompt_hook_uninstall",
                &config_path,
            );
        }
        say!(
            self,
            "  hook: {}",
            before.line(
                self.uninstall_errors,
                dry_run,
                "managed UserPromptSubmit entry"
            )
        );
        self.uninstall_managed_agent_instructions_path(
            "Kimi Code CLI",
            &instructions_path,
            dry_run,
        );
        self.uninstall_agent_skill_path("Kimi Code CLI", &skills_dir, dry_run);
    }

    /// `uninstall_rovo_durable_context`.
    fn uninstall_rovo_durable_context(
        &mut self,
        home: &std::path::Path,
        dry_run: bool,
    ) {
        let instructions_path = append_path(home, ".rovodev/AGENTS.md");
        let skills_dir = append_path(home, ".rovodev/skills");
        let agent_path =
            append_path(home, ".rovodev/subagents/codebase-memory.md");
        self.uninstall_managed_agent_instructions(
            "Rovo Dev CLI",
            &instructions_path,
            dry_run,
        );
        self.uninstall_agent_skill("Rovo Dev CLI", &skills_dir, dry_run);
        self.uninstall_tiered_agent_profiles(
            profile_set(
                "Rovo Dev CLI",
                &agent_path,
                None,
                LegacyVerifyAgent::Rovo,
                GraphDialect::Rovo,
            ),
            dry_run,
        );
    }

    /// `uninstall_amp_durable_context`.
    fn uninstall_amp_durable_context(
        &mut self,
        home: &std::path::Path,
        dry_run: bool,
    ) {
        let instructions_path = append_path(home, ".config/amp/AGENTS.md");
        let skills_dir = append_path(home, ".config/agents/skills");
        self.uninstall_managed_agent_instructions(
            "Amp",
            &instructions_path,
            dry_run,
        );
        self.uninstall_agent_skill("Amp", &skills_dir, dry_run);
    }

    /// `uninstall_codebuddy_durable_context`.
    fn uninstall_codebuddy_durable_context(
        &mut self,
        home: &std::path::Path,
        dry_run: bool,
    ) {
        let instructions_path = append_path(home, ".codebuddy/CODEBUDDY.md");
        let skills_dir = append_path(home, ".codebuddy/skills");
        let agent_path =
            append_path(home, ".codebuddy/agents/codebase-memory.md");
        self.uninstall_managed_agent_instructions(
            "CodeBuddy Code CLI",
            &instructions_path,
            dry_run,
        );
        self.uninstall_agent_skill("CodeBuddy Code CLI", &skills_dir, dry_run);
        self.uninstall_tiered_agent_profiles(
            profile_set(
                "CodeBuddy Code CLI",
                &agent_path,
                None,
                LegacyVerifyAgent::CodeBuddy,
                GraphDialect::Codebuddy,
            ),
            dry_run,
        );
    }

    /// `uninstall_bob_durable_context`.
    fn uninstall_bob_durable_context(
        &mut self,
        home: &std::path::Path,
        ide: bool,
        dry_run: bool,
    ) {
        let rules_path = append_path(home, ".bob/rules/codebase-memory.md");
        self.uninstall_managed_agent_instructions(
            if ide { "IBM Bob IDE" } else { "IBM Bob Shell" },
            &rules_path,
            dry_run,
        );
        if ide {
            let skills_dir = append_path(home, ".bob/skills");
            self.uninstall_agent_skill("IBM Bob IDE", &skills_dir, dry_run);
        }
    }

    /// `uninstall_pochi_durable_context`.
    fn uninstall_pochi_durable_context(
        &mut self,
        home: &std::path::Path,
        dry_run: bool,
    ) {
        let instructions_path = append_path(home, ".pochi/README.pochi.md");
        let skills_dir = append_path(home, ".pochi/skills");
        let agent_path = append_path(home, ".pochi/agents/codebase-memory.md");
        self.uninstall_managed_agent_instructions(
            "Pochi",
            &instructions_path,
            dry_run,
        );
        self.uninstall_agent_skill("Pochi", &skills_dir, dry_run);
        self.uninstall_tiered_agent_profiles(
            profile_set(
                "Pochi",
                &agent_path,
                None,
                LegacyVerifyAgent::Pochi,
                GraphDialect::Pochi,
            ),
            dry_run,
        );
    }

    /// `uninstall_omp_durable_context`.
    fn uninstall_omp_durable_context(
        &mut self,
        registry: &RegistryContext,
        dry_run: bool,
    ) {
        let Some(agent_dir) = registry.omp_dir().map(std::path::PathBuf::from)
        else {
            self.record_error(true, "Oh My Pi (omp)", "context_resolve", "omp");
            return;
        };
        let skills_dir =
            crate::install::engine::append_path(&agent_dir, "skills");
        let agent_path = crate::install::engine::append_path(
            &agent_dir,
            "agents/codebase-memory.md",
        );
        self.uninstall_agent_skill_path("Oh My Pi (omp)", &skills_dir, dry_run);
        self.uninstall_tiered_agent_profiles(
            profile_set_path(
                "Oh My Pi (omp)",
                agent_path.as_os_str(),
                None,
                LegacyVerifyAgent::Omp,
                GraphDialect::Omp,
            ),
            dry_run,
        );
    }

    /// `uninstall_agent_client_registry`.
    pub(in crate::install) fn uninstall_agent_client_registry(
        &mut self,
        home: &std::path::Path,
        dry_run: bool,
    ) {
        let registry = RegistryContext::init(home);
        self.uninstall_registry_clients(&registry, dry_run);
    }

    pub(super) fn uninstall_registry_clients(
        &mut self,
        registry: &RegistryContext,
        dry_run: bool,
    ) {
        let home = registry.home.as_path();
        let options = registry.options();
        let binary_path = installed_binary_path(home);
        let binary_path = binary_path.as_str();
        for profile in (0..agent_client_count()).filter_map(agent_client_at) {
            if !agent_client_cleanup_candidate(profile.id, &options) {
                continue;
            }
            say!(self, "{}:", profile.display_name);
            let mut config_path = std::path::PathBuf::new();
            let mut config_resolved = false;
            if profile.capabilities & CAP_MCP != 0 {
                match (resolve_path(profile, &options), profile.remove_mcp) {
                    (Some(path), Some(remove_mcp)) => {
                        config_resolved = true;
                        let display = crate::install::engine::shown(&path);
                        let before =
                            Before::read(self.uninstall_errors, [&path]);
                        let edit_result = if dry_run {
                            AgentEdit::Ok
                        } else {
                            remove_mcp(profile.id, &path, binary_path)
                        };
                        if edit_result == AgentEdit::Foreign {
                            say!(
                                self,
                                "  mcp: preserved modified or foreign entry in {display}"
                            );
                        } else if edit_result != AgentEdit::Ok {
                            self.record_error(
                                true,
                                profile.display_name,
                                "mcp_uninstall",
                                &path,
                            );
                        } else {
                            say!(
                                self,
                                "  mcp: {} from {display}",
                                before.line(
                                    self.uninstall_errors,
                                    dry_run,
                                    "canonical entry"
                                )
                            );
                        }
                        config_path = path.into();
                    }
                    _ => self.record_error(
                        true,
                        profile.display_name,
                        "mcp_resolve",
                        profile.stable_id,
                    ),
                }
            }

            match profile.id {
                AgentClientId::Qoder => self.uninstall_qoder_durable_context(
                    home,
                    binary_path,
                    &config_path,
                    config_resolved,
                    dry_run,
                ),
                AgentClientId::Kimi => {
                    self.uninstall_kimi_durable_context(registry, dry_run)
                }
                AgentClientId::GitlabDuo => self
                    .uninstall_gitlab_durable_context(
                        registry,
                        binary_path,
                        dry_run,
                    ),
                AgentClientId::RovoDev => {
                    self.uninstall_rovo_durable_context(home, dry_run)
                }
                AgentClientId::Amp => {
                    self.uninstall_amp_durable_context(home, dry_run)
                }
                AgentClientId::Devin => self.uninstall_devin_durable_context(
                    registry,
                    binary_path,
                    &config_path,
                    config_resolved,
                    dry_run,
                ),
                AgentClientId::Codebuddy => {
                    self.uninstall_codebuddy_durable_context(home, dry_run)
                }
                AgentClientId::IbmBobIde => {
                    self.uninstall_bob_durable_context(home, true, dry_run)
                }
                AgentClientId::IbmBobShell => {
                    self.uninstall_bob_durable_context(home, false, dry_run)
                }
                AgentClientId::Pochi => {
                    self.uninstall_pochi_durable_context(home, dry_run)
                }
                AgentClientId::Pi => {
                    self.uninstall_pi_durable_context(home, dry_run)
                }
                AgentClientId::Omp => {
                    self.uninstall_omp_durable_context(registry, dry_run)
                }
                AgentClientId::Agentty => {
                    let skills_dir = append_path(home, ".agentty/skills");
                    self.uninstall_agent_skill(
                        profile.display_name,
                        &skills_dir,
                        dry_run,
                    );
                }
                _ => {}
            }
        }
    }
}
