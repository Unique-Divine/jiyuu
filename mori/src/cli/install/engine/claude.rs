//! Claude Code: skills, tiered profiles, the MCP entry, hooks and the hook
//! scripts.

use std::path::{Path, PathBuf};

use super::shared::{Before, ClaudeEnv, removed_word};
use super::{
    BUF_1K, Engine, ProfileSet, append_path, dir_exists,
    prepare_config_parent_os, say,
};
use crate::client_config::{
    self, AgentEdit, LegacyVerifyAgent, legacy_verify_agent_content,
};
use crate::clients::{GraphDialect, claude_config_path, claude_user_path};
use crate::hooks::{self, ClaudeScript};

const SCRIPTS: [ClaudeScript; 3] = [
    ClaudeScript::Gate,
    ClaudeScript::Session,
    ClaudeScript::Subagent,
];

fn bounded_child(base: &Path, suffix: &str) -> Option<PathBuf> {
    let path = append_path(base, suffix);
    (path.as_os_str().len() < BUF_1K).then_some(path)
}

fn profiles<'a>(agent_path: &'a Path, binary_path: &'a str) -> ProfileSet<'a> {
    ProfileSet {
        label: "Claude Code",
        verify_path: agent_path.as_os_str(),
        binary_path: Some(binary_path),
        legacy_verify_content: Some(legacy_verify_agent_content(
            LegacyVerifyAgent::Claude,
        )),
        dialect: GraphDialect::Claude,
        force_handoff: false,
    }
}

impl Engine<'_> {
    /// `remove_claude_owned_hook_scripts`: delete the hook scripts that
    /// still hold what the installer wrote. Returns false on any failure.
    pub(in crate::install) fn remove_claude_owned_hook_scripts(
        &mut self,
        config_dir: &(impl AsRef<Path> + ?Sized),
        binary_path: &str,
        uninstall: bool,
    ) -> bool {
        let released_gate = hooks::build_released_gate_script(binary_path).ok();
        let hooks_dir = bounded_child(config_dir.as_ref(), "hooks");
        let op = if uninstall {
            "hook_script_uninstall"
        } else {
            "hook_script_disable"
        };
        let mut ok = true;
        for script in SCRIPTS {
            let name = script.name();
            let legacy: Vec<&str> = match script {
                ClaudeScript::Gate => {
                    released_gate.as_deref().into_iter().collect()
                }
                ClaudeScript::Session => vec![hooks::RELEASED_SESSION_SCRIPT],
                ClaudeScript::Subagent => vec![hooks::RELEASED_SUBAGENT_SCRIPT],
            };
            let script_path = hooks_dir
                .as_deref()
                .and_then(|dir| bounded_child(dir, name));
            let Ok(current) =
                hooks::build_current_hook_script(script, binary_path)
            else {
                self.record_error(uninstall, "Claude Code", op, name);
                ok = false;
                continue;
            };
            if !script_path.as_deref().is_some_and(|path| {
                hooks::remove_owned_hook_script_path(path, &current, &legacy)
                    .is_ok()
            }) {
                self.record_error(
                    uninstall,
                    "Claude Code",
                    op,
                    &script_path
                        .as_deref()
                        .unwrap_or(Path::new(name))
                        .to_string_lossy(),
                );
                ok = false;
            }
            #[cfg(windows)]
            if !hooks_dir.as_deref().is_some_and(|dir| {
                hooks::remove_owned_legacy_hook_script_path(
                    dir,
                    script.legacy_name(),
                    &current,
                    &legacy,
                )
                .is_ok()
            }) {
                let legacy_path = hooks_dir
                    .as_deref()
                    .and_then(|dir| bounded_child(dir, script.legacy_name()));
                self.record_error(
                    uninstall,
                    "Claude Code",
                    "legacy_hook_script_uninstall",
                    &legacy_path
                        .as_deref()
                        .unwrap_or(Path::new(script.legacy_name()))
                        .to_string_lossy(),
                );
                ok = false;
            }
        }
        ok
    }

    /// `install_claude_code_config`.
    pub(in crate::install) fn install_claude_code_config(
        &mut self,
        home: &str,
        binary_path: &str,
        force: bool,
        dry_run: bool,
    ) {
        let dirs = claude_config_path(Path::new(home))
            .zip(claude_user_path(Path::new(home)));
        let Some((config_dir, user_root)) =
            self.addressable(false, "Claude Code", dirs)
        else {
            return;
        };
        let skills_dir = append_path(&config_dir, "skills");
        let agent_path = append_path(&config_dir, "agents/codebase-memory.md");

        if self.planning() {
            self.plan_record(
                "Claude Code",
                "skill",
                &append_path(&skills_dir, "codebase-memory/SKILL.md")
                    .to_string_lossy(),
            );
            self.install_tiered_agent_profiles(
                profiles(&agent_path, binary_path),
                dry_run,
            );
            self.plan_record(
                "Claude Code",
                "mcp_config",
                &append_path(&user_root, ".claude.json").to_string_lossy(),
            );
            self.plan_record(
                "Claude Code",
                "hook",
                &append_path(&config_dir, "settings.json").to_string_lossy(),
            );
            for script in SCRIPTS {
                self.plan_record(
                    "Claude Code",
                    "hook",
                    &append_path(
                        &config_dir,
                        &format!("hooks/{}", script.name()),
                    )
                    .to_string_lossy(),
                );
            }
            return;
        }

        say!(self, "Claude Code:");
        let skill_count =
            client_config::install_skills_path(&skills_dir, force, dry_run);
        say!(self, "  skills: {skill_count} installed");
        self.install_tiered_agent_profiles(
            profiles(&agent_path, binary_path),
            dry_run,
        );
        if client_config::remove_empty_directory_path(
            &append_path(&skills_dir, "codebase-memory-mcp"),
            dry_run,
        ) {
            say!(self, "  removed old monolithic skill");
        }

        // ~/.claude/.mcp.json is not a documented Claude Code MCP location.
        // Remove only our legacy entry there.
        let legacy_mcp_path = append_path(&config_dir, ".mcp.json");
        if !dry_run
            && std::fs::metadata(&legacy_mcp_path).is_ok()
            && client_config::remove_editor_mcp_owned_path(
                binary_path,
                &legacy_mcp_path,
            ) != AgentEdit::Ok
        {
            self.record_error(
                false,
                "Claude Code",
                "legacy_mcp_cleanup",
                &legacy_mcp_path.to_string_lossy(),
            );
        }

        let mcp_path = append_path(&user_root, ".claude.json");
        if !dry_run
            && (!prepare_config_parent_os(mcp_path.as_os_str())
                || client_config::install_editor_mcp_path(
                    binary_path,
                    &mcp_path,
                ) != AgentEdit::Ok)
        {
            self.record_error(
                false,
                "Claude Code",
                "mcp_install",
                &mcp_path.to_string_lossy(),
            );
        }
        say!(self, "  mcp: {}", mcp_path.display());

        let settings_path = append_path(&config_dir, "settings.json");
        self.install_claude_hooks(
            home,
            binary_path,
            &config_dir,
            &settings_path,
            dry_run,
        );

        // When CLAUDE_CONFIG_DIR is set and a legacy ~/.claude tree still
        // exists, mention it so stale files can be cleaned up.
        if !home.is_empty() {
            let legacy_dir = format!("{home}/.claude");
            if Path::new(&legacy_dir) != config_dir && dir_exists(&legacy_dir) {
                let _ = writeln!(
                    self.err,
                    "  note: $CLAUDE_CONFIG_DIR={} used; legacy {legacy_dir} still exists.\n        \
                     Remove stale {{skills,hooks,settings.json,.mcp.json}} there if no longer needed.",
                    config_dir.display()
                );
            }
        }
    }

    fn install_claude_hooks(
        &mut self,
        home: &str,
        binary_path: &str,
        config_dir: &Path,
        settings_path: &Path,
        dry_run: bool,
    ) {
        let env = ClaudeEnv::read();
        let context = env.context();
        let binary = Some(binary_path);
        if !self.hooks {
            if !dry_run {
                let removals = [
                    hooks::remove_claude_hooks_path(
                        &context,
                        settings_path.as_os_str(),
                        binary,
                    ),
                    hooks::remove_session_hooks_path(
                        &context,
                        settings_path.as_os_str(),
                        binary,
                    ),
                    hooks::remove_claude_subagent_hooks_path(
                        &context,
                        settings_path.as_os_str(),
                        binary,
                    ),
                ];
                for removal in removals {
                    if removal.is_err() {
                        self.record_error(
                            false,
                            "Claude Code",
                            "hook_disable",
                            &settings_path.to_string_lossy(),
                        );
                    }
                }
                self.remove_claude_owned_hook_scripts(
                    config_dir,
                    binary_path,
                    false,
                );
            }
            self.print_hooks_skipped();
            return;
        }
        // A dry run predicts each refusal read-only: the real install will
        // not rewrite a script that is not ours.
        let mut installed = SCRIPTS.map(|script| {
            dry_run
                && hooks::hook_script_write_would_succeed(
                    &context,
                    home,
                    binary_path,
                    script.name(),
                )
        });
        if !dry_run {
            type Register = fn(
                &hooks::ClaudeContext<'_>,
                &std::ffi::OsStr,
                Option<&str>,
            ) -> hooks::HookResult;
            let register: [Register; 3] = [
                hooks::upsert_claude_hooks_path,
                hooks::upsert_session_hooks_path,
                hooks::upsert_claude_subagent_hooks_path,
            ];
            for (index, script) in SCRIPTS.into_iter().enumerate() {
                installed[index] = hooks::install_claude_hook_script(
                    &context,
                    script,
                    home,
                    binary_path,
                );
                // A failed script write must never remove existing hook
                // entries. Entry removal belongs to uninstall only.
                if !installed[index] {
                    self.record_error(
                        false,
                        "Claude Code",
                        "hook_script_install",
                        &append_path(
                            config_dir,
                            &format!("hooks/{}", script.name()),
                        )
                        .to_string_lossy(),
                    );
                } else if register[index](
                    &context,
                    settings_path.as_os_str(),
                    binary,
                )
                .is_err()
                {
                    installed[index] = false;
                    self.record_error(
                        false,
                        "Claude Code",
                        "hook_register",
                        &settings_path.to_string_lossy(),
                    );
                }
            }
        }
        let [gate_ok, session_ok, subagent_ok] = installed;
        if gate_ok {
            say!(
                self,
                "  hooks: PreToolUse Grep/Glob/Bash search augmentation + PostToolUse Read coverage (non-blocking)"
            );
        }
        if session_ok {
            say!(
                self,
                "  hooks: SessionStart (MCP usage reminder on startup/resume/clear/compact)"
            );
        }
        if subagent_ok {
            say!(
                self,
                "  hooks: SubagentStart (MCP usage reminder for subagents)"
            );
        }
        if dry_run {
            // Name every script the real run would refuse.
            for (script, ok) in SCRIPTS.into_iter().zip(installed) {
                if !ok {
                    say!(
                        self,
                        "  hooks: {}/hooks/{} would be skipped — the file there is not ours \
                         (modified, or written by another install), so the rewrite is refused \
                         and existing hook entries are left untouched",
                        config_dir.display(),
                        script.name()
                    );
                }
            }
        }
    }

    /// `uninstall_claude_code`.
    pub(in crate::install) fn uninstall_claude_code(
        &mut self,
        home: &str,
        installed_binary: &str,
        dry_run: bool,
    ) {
        let dirs = claude_config_path(Path::new(home))
            .zip(claude_user_path(Path::new(home)));
        let Some((config_dir, user_root)) =
            self.addressable(true, "Claude Code", dirs)
        else {
            return;
        };
        let removed = client_config::remove_skills_path(
            &append_path(&config_dir, "skills"),
            dry_run,
        );
        say!(
            self,
            "Claude Code: {removed} skill(s) {}",
            removed_word(dry_run)
        );
        let agent_path = append_path(&config_dir, "agents/codebase-memory.md");
        self.uninstall_tiered_agent_profiles(
            profiles(&agent_path, installed_binary),
            dry_run,
        );

        let mcp_path = append_path(&config_dir, ".mcp.json");
        let user_mcp_path = append_path(&user_root, ".claude.json");
        let before = Before::read([&mcp_path, &user_mcp_path]);
        if !dry_run
            && client_config::remove_editor_mcp_owned_path(
                installed_binary,
                &mcp_path,
            ) != AgentEdit::Ok
        {
            self.record_error(
                true,
                "Claude Code",
                "legacy_mcp_uninstall",
                &mcp_path.to_string_lossy(),
            );
        }

        let mcp_path = user_mcp_path;
        if !dry_run
            && client_config::remove_editor_mcp_owned_path(
                installed_binary,
                &mcp_path,
            ) != AgentEdit::Ok
        {
            self.record_error(
                true,
                "Claude Code",
                "mcp_uninstall",
                &mcp_path.to_string_lossy(),
            );
        }
        say!(self, "  {}", before.line(dry_run, "MCP config entry"));

        let settings_path = append_path(&config_dir, "settings.json");
        let before = Before::read(std::iter::once(settings_path.clone()).chain(
            SCRIPTS.map(|script| {
                append_path(&config_dir, &format!("hooks/{}", script.name()))
            }),
        ));
        if !dry_run {
            let env = ClaudeEnv::read();
            let context = env.context();
            let binary = Some(installed_binary);
            let removals = [
                (
                    hooks::remove_claude_hooks_path(
                        &context,
                        settings_path.as_os_str(),
                        binary,
                    ),
                    "pretool_hook_uninstall",
                ),
                (
                    hooks::remove_session_hooks_path(
                        &context,
                        settings_path.as_os_str(),
                        binary,
                    ),
                    "session_hook_uninstall",
                ),
                (
                    hooks::remove_claude_subagent_hooks_path(
                        &context,
                        settings_path.as_os_str(),
                        binary,
                    ),
                    "subagent_hook_uninstall",
                ),
            ];
            for (removal, operation) in removals {
                if removal.is_err() {
                    self.record_error(
                        true,
                        "Claude Code",
                        operation,
                        &settings_path.to_string_lossy(),
                    );
                }
            }
            self.remove_claude_owned_hook_scripts(
                &config_dir,
                installed_binary,
                true,
            );
        }
        say!(
            self,
            "  {}",
            before.line(
                dry_run,
                "PreToolUse + SessionStart + SubagentStart hooks"
            )
        );
    }
}
