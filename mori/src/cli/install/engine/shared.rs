//! Uninstall steps and path helpers more than one agent block uses.

use std::path::{Path, PathBuf};

use super::{
    Engine, append_path, deps::home_path, say, text_remove_owned_document,
};
use crate::client_config::{self, AgentEdit, McpEditFn};
use crate::hooks::{self, ClaudeContext};

/// `cbm_agent_installed_binary_path`: where older installs put the binary.
/// `None` when that path is not UTF-8.
pub(in crate::install) fn installed_binary_path(
    home: &std::path::Path,
) -> Option<String> {
    let leaf = if cfg!(windows) {
        "codebase-memory-mcp.exe"
    } else {
        "codebase-memory-mcp"
    };
    append_path(home, &format!(".local/bin/{leaf}"))
        .into_os_string()
        .into_string()
        .ok()
}

/// The binary a removal looks for when the real path is not UTF-8. JSON,
/// TOML, YAML and the owned text documents cannot hold such a path, so no
/// entry or script on disk is ours and there is nothing to remove. This
/// text passes the editors' checks, which want our binary's name, and is
/// no path an install wrote, so every removal finds nothing and reports
/// no error. The reference C
/// reported an error for each such step and exited 1.
pub(in crate::install) const UNOWNED_BINARY: &str =
    "/home that is not UTF-8/.local/bin/codebase-memory-mcp";

/// The text removals compare with: the installed binary, or the text that
/// owns nothing.
pub(in crate::install) fn owned_binary_text(home: &std::path::Path) -> String {
    installed_binary_path(home).unwrap_or_else(|| UNOWNED_BINARY.to_owned())
}

/// The process state Claude Code hook edits read: `$CLAUDE_CONFIG_DIR`.
pub(in crate::install) struct ClaudeEnv {
    config_dir: Option<std::ffi::OsString>,
}

impl ClaudeEnv {
    pub(in crate::install) fn read() -> Self {
        Self {
            config_dir: super::env("CLAUDE_CONFIG_DIR", super::BUF_1K),
        }
    }

    pub(in crate::install) fn context(&self) -> ClaudeContext<'_> {
        ClaudeContext {
            config_dir: self.config_dir.as_deref(),
        }
    }
}

/// How a count of removed things reads: a dry run removed none of them.
pub(in crate::install) fn removed_word(dry_run: bool) -> &'static str {
    if dry_run {
        "would be removed"
    } else {
        "removed"
    }
}

/// `cbm_remove_managed_instructions`: remove our block, then the file when
/// that left it empty.
fn remove_managed_instructions(instructions_path: &std::path::Path) -> bool {
    if client_config::remove_instructions_path(instructions_path)
        != AgentEdit::Ok
    {
        return false;
    }
    let emptied = std::fs::symlink_metadata(instructions_path)
        .is_ok_and(|state| state.is_file() && state.len() == 0);
    !emptied || std::fs::remove_file(instructions_path).is_ok()
}

/// Text every file an older install wrote or edited carries: the server
/// key, the block markers, the hook script names or the hook command.
const LEGACY_TEXT: [&[u8]; 3] = [b"codebase-memory", b"cbm-", b"hook-augment"];

/// The files one uninstall step may edit, read before the step so its line
/// says what happened to them.
pub(in crate::install) struct Before {
    files: Vec<(PathBuf, Option<Vec<u8>>)>,
    /// `Engine::uninstall_errors` when the step began.
    errors: u32,
}

impl Before {
    pub(in crate::install) fn read<P: AsRef<Path>>(
        errors: u32,
        paths: impl IntoIterator<Item = P>,
    ) -> Self {
        let files = paths
            .into_iter()
            .map(|path| {
                let path = path.as_ref().to_owned();
                let bytes = std::fs::read(&path).ok();
                (path, bytes)
            })
            .collect();
        Self { files, errors }
    }

    /// The step's line. `errors` is `Engine::uninstall_errors` after the
    /// step: one that recorded an error "could not remove {what}", even
    /// when it changed some of its files. Otherwise "removed {what}" when
    /// a file changed and "no {what} to remove" when none did.
    ///
    /// A dry run writes nothing, so it cannot know what a real run would
    /// keep as foreign or modified. It says "may remove {what}" when a
    /// file carries legacy text and "no {what} to remove" when none does.
    pub(in crate::install) fn line(
        &self,
        errors: u32,
        dry_run: bool,
        what: &str,
    ) -> String {
        if errors > self.errors {
            return format!("could not remove {what}");
        }
        // shortcut: a dry run matches text anywhere in the file, hence
        // "may"; say "would remove" once the editors can report ownership
        // without writing.
        let found = self.files.iter().any(|(path, before)| {
            if dry_run {
                before.as_deref().is_some_and(|bytes| {
                    LEGACY_TEXT.iter().any(|text| {
                        bytes.windows(text.len()).any(|part| part == *text)
                    })
                })
            } else {
                std::fs::read(path).ok() != *before
            }
        });
        match (found, dry_run) {
            (false, _) => format!("no {what} to remove"),
            (true, true) => format!("may remove {what}"),
            (true, false) => format!("removed {what}"),
        }
    }
}

impl Engine<'_> {
    /// `uninstall_agent_mcp_instr`: the MCP entry and, when given, the
    /// instructions of one agent. `remove_mcp` takes the installed binary
    /// path and the config path.
    pub(in crate::install) fn uninstall_agent_mcp_instr(
        &mut self,
        name: &str,
        config_path: &(impl AsRef<std::path::Path> + ?Sized),
        instr_path: Option<&std::path::Path>,
        dry_run: bool,
        remove_mcp: McpEditFn,
    ) {
        self.uninstall_agent_mcp_instr_path(
            name,
            config_path.as_ref(),
            instr_path,
            dry_run,
            remove_mcp,
        );
    }

    pub(super) fn uninstall_agent_mcp_instr_path(
        &mut self,
        name: &str,
        config_path: &std::path::Path,
        instr_path: Option<&std::path::Path>,
        dry_run: bool,
        remove_mcp: impl FnOnce(&str, &std::path::Path) -> AgentEdit,
    ) {
        let before = Before::read(self.uninstall_errors, [config_path]);
        let edit = if dry_run {
            AgentEdit::Ok
        } else {
            // The C reads the process home here, not the home it was given.
            let binary_path =
                owned_binary_text(&home_path().unwrap_or_default());
            remove_mcp(&binary_path, config_path)
        };
        match edit {
            AgentEdit::Error => {
                self.record_error(true, name, "mcp_uninstall", &config_path);
                say!(self, "{name}: could not remove MCP config entry");
            }
            AgentEdit::Ok => {
                say!(
                    self,
                    "{name}: {}",
                    before.line(
                        self.uninstall_errors,
                        dry_run,
                        "MCP config entry"
                    )
                )
            }
            _ => say!(self, "{name}: preserved modified or foreign MCP entry"),
        }
        if let Some(instr_path) = instr_path {
            let before = Before::read(self.uninstall_errors, [instr_path]);
            if !dry_run
                && client_config::remove_instructions_path(instr_path)
                    != AgentEdit::Ok
            {
                self.record_error(
                    true,
                    name,
                    "instructions_uninstall",
                    &instr_path,
                );
            }
            say!(
                self,
                "  {}",
                before.line(self.uninstall_errors, dry_run, "instructions")
            );
        }
    }

    /// `uninstall_agent_skill`.
    pub(in crate::install) fn uninstall_agent_skill(
        &mut self,
        label: &str,
        skills_dir: &(impl AsRef<std::path::Path> + ?Sized),
        dry_run: bool,
    ) {
        self.uninstall_agent_skill_path(label, skills_dir.as_ref(), dry_run);
    }

    pub(super) fn uninstall_agent_skill_path(
        &mut self,
        label: &str,
        skills_dir: &std::path::Path,
        dry_run: bool,
    ) {
        let removed = client_config::remove_skills_path(skills_dir, dry_run);
        say!(self, "  {label} skill: {removed} {}", removed_word(dry_run));
    }

    /// `uninstall_managed_agent_instructions`.
    pub(in crate::install) fn uninstall_managed_agent_instructions(
        &mut self,
        label: &str,
        instructions_path: &(impl AsRef<std::path::Path> + ?Sized),
        dry_run: bool,
    ) {
        self.uninstall_managed_agent_instructions_path(
            label,
            instructions_path.as_ref(),
            dry_run,
        );
    }

    pub(super) fn uninstall_managed_agent_instructions_path(
        &mut self,
        label: &str,
        instructions_path: &std::path::Path,
        dry_run: bool,
    ) {
        let before = Before::read(self.uninstall_errors, [instructions_path]);
        if !dry_run && !remove_managed_instructions(instructions_path) {
            self.record_error(
                true,
                label,
                "instructions_uninstall",
                &instructions_path,
            );
        }
        say!(
            self,
            "  instructions: {}",
            before.line(self.uninstall_errors, dry_run, "managed context")
        );
    }

    /// `remove_cline_context_hooks`: delete the Cline adapter scripts that
    /// still match what the installer wrote. Returns false on any failure.
    pub(in crate::install) fn remove_cline_context_hooks(
        &mut self,
        cline_root: &Path,
        binary_path: &str,
        dry_run: bool,
        uninstalling: bool,
    ) -> bool {
        let mut ok = true;
        for event in hooks::CLINE_CONTEXT_EVENTS {
            let (Ok(hook_path), Ok(script)) = (
                hooks::cline_hook_path(cline_root, event),
                hooks::build_cline_context_script(binary_path, event),
            ) else {
                ok = false;
                self.record_error(uninstalling, "Cline", "hook_resolve", event);
                continue;
            };
            if dry_run {
                say!(self, "  hook: would remove owned {event} adapter");
                continue;
            }
            let result = text_remove_owned_document(&hook_path, &script);
            if result < 0 {
                ok = false;
                self.record_error(
                    uninstalling,
                    "Cline",
                    if uninstalling {
                        "hook_uninstall"
                    } else {
                        "legacy_hook_cleanup"
                    },
                    &hook_path,
                );
            } else if result == 1 {
                say!(self, "  hook: preserved modified {event} adapter");
            }
        }
        ok
    }

    /// `reconcile_cline_context_hooks`.
    pub(in crate::install) fn reconcile_cline_context_hooks(
        &mut self,
        cline_root: &Path,
        binary_path: &str,
        dry_run: bool,
    ) {
        if self.planning() {
            return;
        }
        if !dry_run {
            self.remove_cline_context_hooks(
                cline_root,
                binary_path,
                false,
                false,
            );
        }
        say!(
            self,
            "  hooks: withheld (file hooks auto-enable and do not reliably inject context)"
        );
    }

    /// `remove_augment_owned_hook_scripts`: each script is rebuilt from the
    /// binary path and deleted only on a byte-for-byte match.
    pub(in crate::install) fn remove_augment_owned_hook_scripts(
        &mut self,
        binary_path: &str,
        session_path: &Path,
        coverage_path: &Path,
        uninstall: bool,
    ) {
        type Build = fn(&str) -> hooks::HookResult<String>;
        let scripts: [(&Path, Build, &str, &str); 2] = [
            (
                session_path,
                hooks::build_augment_session_script,
                "session_script_build",
                if uninstall {
                    "session_script_uninstall"
                } else {
                    "session_script_disable"
                },
            ),
            (
                coverage_path,
                hooks::build_augment_coverage_script,
                "coverage_script_build",
                if uninstall {
                    "coverage_script_uninstall"
                } else {
                    "coverage_script_disable"
                },
            ),
        ];
        for (path, build, build_op, remove_op) in scripts {
            match build(binary_path) {
                Err(_) => self.record_error(
                    uninstall,
                    "Augment/Auggie",
                    build_op,
                    path,
                ),
                Ok(script) => {
                    if text_remove_owned_document(path, &script) < 0 {
                        self.record_error(
                            uninstall,
                            "Augment/Auggie",
                            remove_op,
                            path,
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "shared_test.rs"]
mod tests;
