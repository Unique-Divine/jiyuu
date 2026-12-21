//! The command-line agents: Codex, Gemini CLI, OpenCode, Antigravity and
//! Aider.

use super::shared::{Before, installed_binary_path};
use super::{
    DIR_MODE, Engine, ProfileSet, file_exists, say, text_remove_managed_block,
};
use super::{yaml_remove_string_list_item, yaml_upsert_string_list_item};
use crate::client_config::{
    self, AgentEdit, CodexHookAction, LegacyVerifyAgent,
    legacy_verify_agent_content,
};
use crate::clients::{
    ADAPTER_MARKER_END, ADAPTER_MARKER_START, DetectedAgents, GraphDialect,
    client_adapter_opencode, codex_user_path, opencode_config_file,
};
use crate::hooks;
use crate::install::engine::append_path;

fn profiles<'a>(
    label: &'a str,
    verify_path: &'a (impl AsRef<std::ffi::OsStr> + ?Sized),
    binary_path: Option<&'a str>,
    agent: LegacyVerifyAgent,
    dialect: GraphDialect,
) -> ProfileSet<'a> {
    profiles_path(label, verify_path.as_ref(), binary_path, agent, dialect)
}

fn profiles_path<'a>(
    label: &'a str,
    verify_path: &'a std::ffi::OsStr,
    binary_path: Option<&'a str>,
    agent: LegacyVerifyAgent,
    dialect: GraphDialect,
) -> ProfileSet<'a> {
    ProfileSet {
        label,
        verify_path,
        binary_path,
        legacy_verify_content: Some(legacy_verify_agent_content(agent)),
        dialect,
        force_handoff: false,
    }
}

/// `uninstall_codex_activation_pointer`.
fn uninstall_codex_activation_pointer(
    path: &std::path::Path,
    dry_run: bool,
) -> bool {
    dry_run || client_config::remove_instructions_path(path) == AgentEdit::Ok
}

impl Engine<'_> {
    /// `install_codex_activation_pointer`.
    fn install_codex_activation_pointer(
        &mut self,
        path: &std::path::Path,
        dry_run: bool,
    ) -> bool {
        if self.planning() {
            self.plan_record("Codex CLI", "instructions", &path);
            return true;
        }
        dry_run
            || client_config::upsert_instructions_path(
                path,
                client_config::CODEX_INSTRUCTIONS,
            ) == AgentEdit::Ok
    }

    /// `report_codex_activation_pointer_install`.
    fn report_codex_activation_pointer_install(
        &mut self,
        path: &std::path::Path,
        installed: bool,
    ) {
        say!(
            self,
            "  instructions: {} (managed activation pointer)",
            crate::install::engine::shown(&path)
        );
        if !installed {
            self.record_error(false, "Codex CLI", "instructions_install", &path);
        }
    }

    /// `report_codex_activation_pointer_uninstall`.
    fn report_codex_activation_pointer_uninstall(
        &mut self,
        path: &std::path::Path,
        removed: bool,
        line: &str,
    ) {
        say!(self, "  instructions: {line}");
        if !removed {
            self.record_error(
                true,
                "Codex CLI",
                "instructions_uninstall",
                &path,
            );
        }
    }

    /// `install_gemini_config`.
    fn install_gemini_config(
        &mut self,
        home: &std::path::Path,
        binary_path: &str,
        dry_run: bool,
    ) {
        let cp = append_path(home, ".gemini/settings.json");
        let ip = append_path(home, ".gemini/GEMINI.md");
        let ap = append_path(home, ".gemini/agents/codebase-memory.md");
        self.install_generic_agent_config(
            "Gemini CLI",
            binary_path,
            &cp,
            Some(&ip),
            dry_run,
            |binary, path| client_config::install_editor_mcp_path(binary, path),
        );
        self.install_tiered_agent_profiles(
            profiles(
                "Gemini CLI",
                &ap,
                Some(binary_path),
                LegacyVerifyAgent::Gemini,
                GraphDialect::Gemini,
            ),
            dry_run,
        );
        if self.planning() {
            self.plan_record("Gemini CLI", "hook", &cp);
            return;
        }
        if !self.hooks {
            if !dry_run {
                let tool_ok = hooks::remove_gemini_hooks(&cp).is_ok();
                let coverage_ok = cfg!(windows)
                    || hooks::remove_gemini_coverage_hook(&cp, binary_path)
                        .is_ok();
                let session_ok = hooks::remove_gemini_session_hooks(&cp).is_ok();
                if !tool_ok || !coverage_ok || !session_ok {
                    self.record_error(false, "Gemini CLI", "hook_disable", &cp);
                }
            }
            self.print_hooks_skipped();
            say!(self, "  subagents: Scout + Verify + Auditor");
            return;
        }
        if !dry_run {
            if hooks::upsert_gemini_hooks(&cp).is_err() {
                self.record_error(
                    false,
                    "Gemini CLI",
                    "before_tool_hook_install",
                    &cp,
                );
            }
            if !cfg!(windows)
                && hooks::upsert_gemini_coverage_hook(&cp, binary_path).is_err()
            {
                self.record_error(
                    false,
                    "Gemini CLI",
                    "after_tool_hook_install",
                    &cp,
                );
            }
            if hooks::upsert_gemini_session_hooks(&cp).is_err() {
                self.record_error(
                    false,
                    "Gemini CLI",
                    "session_hook_install",
                    &cp,
                );
            }
        }
        if cfg!(windows) {
            say!(
                self,
                "  hooks: BeforeTool + SessionStart; AfterTool coverage withheld (executor unknown)"
            );
        } else {
            say!(
                self,
                "  hooks: BeforeTool + AfterTool read_file + SessionStart"
            );
        }
        say!(self, "  subagents: Scout + Verify + Auditor");
    }

    /// The Codex block of `install_cli_agent_configs`.
    fn install_codex_config(
        &mut self,
        home: &std::path::Path,
        binary_path: &str,
        force: bool,
        dry_run: bool,
    ) {
        let Some(config_dir) = self.addressable(
            false,
            "Codex CLI",
            codex_user_path(std::path::Path::new(home)),
        ) else {
            return;
        };
        let cp = crate::install::engine::append_path(&config_dir, "config.toml");
        let ip = crate::install::engine::append_path(&config_dir, "AGENTS.md");
        let ap = crate::install::engine::append_path(
            &config_dir,
            "agents/codebase-memory.toml",
        );
        // A broken hook config must not keep legacy full guidance active.
        let pointer_installed =
            self.install_codex_activation_pointer(&ip, dry_run);
        let hooks_json =
            crate::install::engine::append_path(&config_dir, "hooks.json");
        let use_hooks_json = std::fs::metadata(&hooks_json).is_ok();
        let commands = hooks::build_augment_command(binary_path)
            .and_then(|unix| {
                hooks::build_augment_command_windows(binary_path)
                    .map(|windows| (unix, windows))
            })
            .ok();
        let preflight_action = if !self.hooks || use_hooks_json {
            CodexHookAction::Remove
        } else {
            CodexHookAction::Upsert
        };
        let preflight_failure = match &commands {
            Some((command, command_windows)) => {
                client_config::reconcile_codex_hooks_command_detailed_path(
                    &cp,
                    command,
                    command_windows,
                    preflight_action,
                    true,
                )
                .err()
            }
            None => None,
        };
        let (command, command_windows) = match commands {
            Some(commands) if preflight_failure.is_none() => commands,
            commands => {
                if !self.planning() {
                    say!(self, "Codex CLI:");
                }
                let reason = preflight_failure.map(|failure| {
                    client_config::codex_hook_failure_name(Some(failure))
                });
                self.record_error_with_reason(
                    false,
                    "Codex CLI",
                    if commands.is_some() {
                        "hook_preflight"
                    } else {
                        "hook_command_build"
                    },
                    &cp,
                    reason,
                );
                if !self.planning() {
                    self.report_codex_activation_pointer_install(
                        &ip,
                        pointer_installed,
                    );
                }
                return;
            }
        };
        self.install_generic_agent_config_path(
            "Codex CLI",
            binary_path,
            &cp,
            None,
            dry_run,
            client_config::upsert_codex_mcp_path,
        );
        if !self.planning() {
            self.report_codex_activation_pointer_install(&ip, pointer_installed);
        }
        self.install_codex_skill(home, &config_dir, force, dry_run);
        self.install_tiered_agent_profiles(
            profiles_path(
                "Codex CLI",
                ap.as_os_str(),
                Some(binary_path),
                LegacyVerifyAgent::Codex,
                GraphDialect::Codex,
            ),
            dry_run,
        );
        // An existing hooks.json means the user keeps Codex hooks in JSON.
        // Writing both representations makes Codex warn about loading two.
        let hook_target = if use_hooks_json { &hooks_json } else { &cp };
        if self.planning() {
            self.plan_record("Codex CLI", "hook", &hook_target);
            return;
        }
        let mut hook_ok = true;
        let mut pretool_written = true;
        if !self.hooks && !dry_run {
            let toml_ok = client_config::reconcile_codex_hooks_command_path(
                &cp,
                &command,
                &command_windows,
                CodexHookAction::Remove,
                false,
            ) == AgentEdit::Ok;
            let json_ok = !std::fs::metadata(&hooks_json).is_ok()
                || hooks::remove_paired_lifecycle_hooks_json_path(
                    hooks_json.as_os_str(),
                    &command,
                )
                .is_ok();
            // The PreToolUse hook shares hooks.json with the lifecycle pair.
            let pretool_ok = !std::fs::metadata(&hooks_json).is_ok()
                || hooks::remove_codex_pretool_hooks_json_path(
                    hooks_json.as_os_str(),
                    &command,
                )
                .is_ok();
            hook_ok = toml_ok && json_ok && pretool_ok;
        } else if !dry_run && use_hooks_json {
            hook_ok = hooks::upsert_paired_lifecycle_hooks_json_path(
                hooks_json.as_os_str(),
                &command,
                Some(&command_windows),
                None,
                hooks::HOOK_TIMEOUT_SEC,
            )
            .is_ok()
                && hooks::upsert_codex_pretool_hooks_json_path(
                    hooks_json.as_os_str(),
                    &command,
                    Some(&command_windows),
                )
                .is_ok()
                && client_config::reconcile_codex_hooks_command_path(
                    &cp,
                    &command,
                    &command_windows,
                    CodexHookAction::Remove,
                    false,
                ) == AgentEdit::Ok;
        } else if !dry_run {
            match client_config::reconcile_codex_hooks_command_detailed_path(
                &cp,
                &command,
                &command_windows,
                CodexHookAction::Upsert,
                false,
            ) {
                Ok(written) => pretool_written = written,
                Err(_) => hook_ok = false,
            }
        }
        if !hook_ok {
            let operation = if self.hooks {
                "hook_install"
            } else {
                "hook_disable"
            };
            self.record_error(false, "Codex CLI", operation, &hook_target);
        } else if !self.hooks {
            self.print_hooks_skipped();
        } else {
            if pretool_written {
                say!(
                    self,
                    "  hooks: SessionStart + SubagentStart + PreToolUse Bash (dynamic graph context)"
                );
            } else {
                say!(
                    self,
                    "  hooks: SessionStart + SubagentStart (dynamic graph context); \
                     PreToolUse skipped: config.toml already has an inline hooks.PreToolUse"
                );
            }
            say!(
                self,
                "  note: non-managed hooks require /hooks trust; definition changes require re-trust"
            );
        }
    }

    /// `install_cli_agent_configs`.
    pub(in crate::install) fn install_cli_agent_configs(
        &mut self,
        agents: &DetectedAgents,
        home: &std::path::Path,
        binary_path: &str,
        force: bool,
        dry_run: bool,
    ) {
        if agents.codex {
            self.install_codex_config(home, binary_path, force, dry_run);
        }
        if agents.gemini {
            self.install_gemini_config(home, binary_path, dry_run);
        }
        if agents.opencode
            && let Some(cp) =
                self.addressable(false, "OpenCode", opencode_config_file(home))
        {
            let ip = append_path(home, ".config/opencode/AGENTS.md");
            let skills_dir = append_path(home, ".config/opencode/skills");
            let ap =
                append_path(home, ".config/opencode/agents/codebase-memory.md");
            self.install_generic_agent_config_path(
                "OpenCode",
                binary_path,
                &cp,
                Some(std::path::Path::new(&ip)),
                dry_run,
                |binary, path| {
                    client_config::upsert_opencode_mcp_path(binary, path)
                },
            );
            self.install_agent_skill("OpenCode", &skills_dir, force, dry_run);
            self.install_tiered_agent_profiles(
                profiles(
                    "OpenCode",
                    &ap,
                    Some(binary_path),
                    LegacyVerifyAgent::OpenCode,
                    GraphDialect::Opencode,
                ),
                dry_run,
            );
            // OpenCode has no hook configuration. A plugin module is its
            // only way to run the graph lookup before a grep or glob.
            let plugin_path =
                append_path(home, ".config/opencode/plugins/cbm-augment.ts");
            if self.hooks {
                self.install_generated_client_extension(
                    "OpenCode",
                    &plugin_path,
                    binary_path,
                    client_adapter_opencode,
                    dry_run,
                );
            } else if !self.planning() {
                if !dry_run
                    && file_exists(&plugin_path)
                    && text_remove_managed_block(
                        &plugin_path,
                        ADAPTER_MARKER_START,
                        ADAPTER_MARKER_END,
                    ) != 0
                {
                    self.record_error(
                        false,
                        "OpenCode",
                        "hook_disable",
                        &plugin_path,
                    );
                }
                self.print_hooks_skipped();
            }
        }
        if agents.antigravity {
            self.install_antigravity_config(home, binary_path, dry_run);
        }
        if agents.aider {
            self.install_aider_config(home, dry_run);
        }
    }

    /// The Antigravity block of `install_cli_agent_configs`.
    fn install_antigravity_config(
        &mut self,
        home: &std::path::Path,
        binary_path: &str,
        dry_run: bool,
    ) {
        // The MCP config is the one Antigravity's CLI and IDE share.
        let cp = append_path(home, ".gemini/config/mcp_config.json");
        let ip = append_path(home, ".gemini/GEMINI.md");
        if !dry_run && !self.planning() {
            client_config::mkdirp_path(
                append_path(home, ".gemini/config").as_os_str(),
                DIR_MODE,
            );
        }
        self.install_generic_agent_config(
            "Antigravity",
            binary_path,
            &cp,
            Some(&ip),
            dry_run,
            client_config::upsert_antigravity_mcp,
        );
        // Older installers put a SessionStart entry in a CLI-only
        // settings file. Clean it up without creating that file.
        if !dry_run && !self.planning() {
            let legacy_settings =
                append_path(home, ".gemini/antigravity-cli/settings.json");
            if file_exists(&legacy_settings)
                && hooks::remove_gemini_session_hooks(&legacy_settings).is_err()
            {
                self.record_error(
                    false,
                    "Antigravity",
                    "legacy_hook_cleanup",
                    &legacy_settings,
                );
            }
        }
    }

    /// The Aider block of `install_cli_agent_configs`.
    fn install_aider_config(&mut self, home: &std::path::Path, dry_run: bool) {
        let cp = append_path(home, ".aider.conf.yml");
        let ip = append_path(home, "CONVENTIONS.md");
        if self.planning() {
            self.plan_record("Aider", "instructions", &ip);
            self.plan_record("Aider", "instructions", &cp);
        } else {
            say!(self, "Aider:");
            if !dry_run {
                // Aider cannot call MCP tools, so it gets the CLI form.
                if client_config::upsert_instructions_path(
                    &ip,
                    client_config::AIDER_INSTRUCTIONS,
                ) != AgentEdit::Ok
                {
                    self.record_error(
                        false,
                        "Aider",
                        "instructions_install",
                        &ip,
                    );
                }
                if yaml_upsert_string_list_item(&cp, "read", &ip) != 0 {
                    self.record_error(false, "Aider", "loader_install", &cp);
                }
            }
            say!(
                self,
                "  instructions: {ip}",
                ip = crate::install::engine::shown(&ip)
            );
            say!(
                self,
                "  loader: {cp}",
                cp = crate::install::engine::shown(&cp)
            );
        }
    }

    /// `uninstall_gemini_config`.
    fn uninstall_gemini_config(
        &mut self,
        home: &std::path::Path,
        dry_run: bool,
    ) {
        let installed_binary = installed_binary_path(home);
        let cp = append_path(home, ".gemini/settings.json");
        let ip = append_path(home, ".gemini/GEMINI.md");
        let ap = append_path(home, ".gemini/agents/codebase-memory.md");
        let before = Before::read(self.uninstall_errors, [&cp, &ip]);
        if !dry_run {
            if client_config::remove_editor_mcp_owned_path(
                &installed_binary,
                &cp,
            ) != AgentEdit::Ok
            {
                self.record_error(true, "Gemini CLI", "mcp_uninstall", &cp);
            }
            if hooks::remove_gemini_hooks(&cp).is_err() {
                self.record_error(
                    true,
                    "Gemini CLI",
                    "before_tool_hook_uninstall",
                    &cp,
                );
            }
            if !cfg!(windows)
                && hooks::remove_gemini_coverage_hook(&cp, &installed_binary)
                    .is_err()
            {
                self.record_error(
                    true,
                    "Gemini CLI",
                    "after_tool_hook_uninstall",
                    &cp,
                );
            }
            if hooks::remove_gemini_session_hooks(&cp).is_err() {
                self.record_error(
                    true,
                    "Gemini CLI",
                    "session_hook_uninstall",
                    &cp,
                );
            }
            if client_config::remove_instructions_path(&ip) != AgentEdit::Ok {
                self.record_error(
                    true,
                    "Gemini CLI",
                    "instructions_uninstall",
                    &ip,
                );
            }
        }
        // Taken here, so a profile that cannot be removed below does not
        // count against this step.
        let line = before.line(
            self.uninstall_errors,
            dry_run,
            "MCP config + hooks + instructions",
        );
        self.uninstall_tiered_agent_profiles(
            profiles(
                "Gemini CLI",
                &ap,
                Some(&installed_binary),
                LegacyVerifyAgent::Gemini,
                GraphDialect::Gemini,
            ),
            dry_run,
        );
        say!(self, "Gemini CLI: {}", line);
    }

    /// The Codex block of `uninstall_cli_agents`.
    fn uninstall_codex_config(&mut self, home: &std::path::Path, dry_run: bool) {
        let Some(config_dir) = self.addressable(
            true,
            "Codex CLI",
            codex_user_path(std::path::Path::new(home)),
        ) else {
            return;
        };
        let cp = crate::install::engine::append_path(&config_dir, "config.toml");
        let ip = crate::install::engine::append_path(&config_dir, "AGENTS.md");
        let ap = crate::install::engine::append_path(
            &config_dir,
            "agents/codebase-memory.toml",
        );
        let before = Before::read(self.uninstall_errors, [&ip]);
        let pointer_removed = uninstall_codex_activation_pointer(&ip, dry_run);
        // The pointer's error is recorded later, with its line.
        let pointer_line = before.line(
            self.uninstall_errors + u32::from(!pointer_removed),
            dry_run,
            "managed activation pointer",
        );
        let installed_binary = installed_binary_path(home);
        let hook_command = hooks::build_augment_command(&installed_binary).ok();
        let hook_command_windows = hook_command.as_ref().and_then(|_| {
            hooks::build_augment_command_windows(&installed_binary).ok()
        });
        let preflight_failure = match (&hook_command, &hook_command_windows) {
            (Some(command), Some(command_windows)) => {
                client_config::reconcile_codex_hooks_command_detailed_path(
                    &cp,
                    command,
                    command_windows,
                    CodexHookAction::Remove,
                    true,
                )
                .err()
            }
            _ => None,
        };
        match (&hook_command, &hook_command_windows) {
            (Some(command), Some(command_windows))
                if preflight_failure.is_none() =>
            {
                self.uninstall_agent_mcp_instr_path(
                    "Codex CLI",
                    &cp,
                    None,
                    dry_run,
                    |binary, path| {
                        client_config::remove_codex_mcp_owned_path(binary, path)
                    },
                );
                self.report_codex_activation_pointer_uninstall(
                    &ip,
                    pointer_removed,
                    &pointer_line,
                );
                if !dry_run
                    && client_config::reconcile_codex_hooks_command_path(
                        &cp,
                        command,
                        command_windows,
                        CodexHookAction::Remove,
                        false,
                    ) != AgentEdit::Ok
                {
                    self.record_error(true, "Codex CLI", "hook_uninstall", &cp);
                }
            }
            _ => {
                say!(self, "Codex CLI:");
                let reason = preflight_failure.map(|failure| {
                    client_config::codex_hook_failure_name(Some(failure))
                });
                self.record_error_with_reason(
                    true,
                    "Codex CLI",
                    "hook_preflight",
                    &cp,
                    reason,
                );
                self.report_codex_activation_pointer_uninstall(
                    &ip,
                    pointer_removed,
                    &pointer_line,
                );
            }
        }
        self.uninstall_codex_skills(home, &config_dir, dry_run);
        self.uninstall_tiered_agent_profiles(
            profiles_path(
                "Codex CLI",
                ap.as_os_str(),
                Some(&installed_binary),
                LegacyVerifyAgent::Codex,
                GraphDialect::Codex,
            ),
            dry_run,
        );
        if !dry_run {
            let hooks_json =
                crate::install::engine::append_path(&config_dir, "hooks.json");
            if std::fs::metadata(&hooks_json).is_ok()
                && !hook_command.as_deref().is_some_and(|command| {
                    hooks::remove_paired_lifecycle_hooks_json_path(
                        hooks_json.as_os_str(),
                        command,
                    )
                    .is_ok()
                        && hooks::remove_codex_pretool_hooks_json_path(
                            hooks_json.as_os_str(),
                            command,
                        )
                        .is_ok()
                })
            {
                self.record_error(
                    true,
                    "Codex CLI",
                    "json_hook_uninstall",
                    &hooks_json,
                );
            }
        }
    }

    /// `uninstall_cli_agents`.
    pub(in crate::install) fn uninstall_cli_agents(
        &mut self,
        agents: &DetectedAgents,
        home: &std::path::Path,
        dry_run: bool,
    ) {
        if agents.codex {
            self.uninstall_codex_config(home, dry_run);
        }
        if agents.gemini {
            self.uninstall_gemini_config(home, dry_run);
        }
        if agents.opencode
            && let Some(cp) =
                self.addressable(true, "OpenCode", opencode_config_file(home))
        {
            let ip = append_path(home, ".config/opencode/AGENTS.md");
            let skills_dir = append_path(home, ".config/opencode/skills");
            let ap =
                append_path(home, ".config/opencode/agents/codebase-memory.md");
            self.uninstall_agent_mcp_instr_path(
                "OpenCode",
                &cp,
                Some(std::path::Path::new(&ip)),
                dry_run,
                |binary, path| {
                    client_config::remove_opencode_mcp_owned_path(binary, path)
                },
            );
            self.uninstall_agent_skill("OpenCode", &skills_dir, dry_run);
            self.uninstall_tiered_agent_profiles(
                profiles(
                    "OpenCode",
                    &ap,
                    None,
                    LegacyVerifyAgent::OpenCode,
                    GraphDialect::Opencode,
                ),
                dry_run,
            );
            let plugin_path =
                append_path(home, ".config/opencode/plugins/cbm-augment.ts");
            self.uninstall_generated_client_extension(
                "OpenCode",
                &plugin_path,
                dry_run,
            );
        }
        if agents.antigravity {
            self.uninstall_antigravity_config(home, dry_run);
        }
        if agents.aider {
            self.uninstall_aider_config(home, dry_run);
        }
    }

    /// The Antigravity block of `uninstall_cli_agents`.
    fn uninstall_antigravity_config(
        &mut self,
        home: &std::path::Path,
        dry_run: bool,
    ) {
        let cp = append_path(home, ".gemini/config/mcp_config.json");
        let ip = append_path(home, ".gemini/GEMINI.md");
        self.uninstall_agent_mcp_instr(
            "Antigravity",
            &cp,
            Some(&ip),
            dry_run,
            client_config::remove_antigravity_mcp_owned,
        );
        if !dry_run {
            let sp = append_path(home, ".gemini/antigravity-cli/settings.json");
            if hooks::remove_gemini_session_hooks(&sp).is_err() {
                self.record_error(
                    true,
                    "Antigravity",
                    "session_hook_uninstall",
                    &sp,
                );
            }
        }
    }

    /// The Aider block of `uninstall_cli_agents`.
    fn uninstall_aider_config(&mut self, home: &std::path::Path, dry_run: bool) {
        let cp = append_path(home, ".aider.conf.yml");
        let ip = append_path(home, "CONVENTIONS.md");
        let before = Before::read(self.uninstall_errors, [&cp, &ip]);
        if !dry_run {
            if yaml_remove_string_list_item(&cp, "read", &ip) != 0 {
                self.record_error(true, "Aider", "loader_uninstall", &cp);
            }
            if client_config::remove_instructions_path(&ip) != AgentEdit::Ok {
                self.record_error(true, "Aider", "instructions_uninstall", &ip);
            }
        }
        say!(
            self,
            "Aider: {}",
            before.line(
                self.uninstall_errors,
                dry_run,
                "instructions + loader reference"
            )
        );
    }
}

#[cfg(test)]
#[path = "cli_agents_test.rs"]
mod tests;
