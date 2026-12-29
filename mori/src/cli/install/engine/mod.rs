//! The multi-agent install engine: the state one install or uninstall run
//! carries, and the write steps every agent client shares.
//!
//! Each agent block ports its C counterpart statement for statement. The C
//! kept run state in globals; here it lives in `Engine`. The agent blocks
//! write hook scripts through C file helpers, so they build only with the
//! native engine.

use std::io::Write;

use super::plan::Plan;
use crate::client_config::{self, AgentEdit, McpEditFn};

#[cfg(feature = "native-engine-abi")]
mod additional_agents;
#[cfg(feature = "native-engine-abi")]
mod claude;
#[cfg(feature = "native-engine-abi")]
mod cli_agents;
#[cfg(feature = "native-engine-abi")]
mod codex_skill;
mod deps;
#[cfg(feature = "native-engine-abi")]
mod editor_agents;
#[cfg(feature = "native-engine-abi")]
mod registry;
#[cfg(feature = "native-engine-abi")]
mod run;
#[cfg(all(test, feature = "native-engine-abi"))]
pub(in crate::install) mod sandbox;
mod selection;
mod shared;
mod tiered;

pub(super) use deps::*;
#[cfg(feature = "native-engine-abi")]
pub(super) use selection::{CLIENT_TOKENS, CLIENTS};
#[cfg(feature = "native-engine-abi")]
pub(super) use shared::UNOWNED_BINARY;
#[cfg(feature = "native-engine-abi")]
pub(super) use tiered::ProfileSet;

/// Print one line to the run's stdout, like the C `printf`.
macro_rules! say {
    ($engine:expr, $($arg:tt)*) => {{
        $crate::install::engine::emit(
            $engine.out,
            format_args!("{}\n", format_args!($($arg)*)),
        );
    }};
}
pub(super) use say;

pub(super) use crate::config_text_edit::{marked_bytes, shown};

/// Write formatted text, paths byte for byte.
pub(super) fn emit(out: &mut dyn Write, text: std::fmt::Arguments<'_>) {
    let _ = out.write_all(&marked_bytes(&text.to_string()));
}

/// The size of the C path buffers. A longer path failed or was cut there.
pub(super) const BUF_1K: usize = 1024;
pub(super) const BUF_8K: usize = 8192;
/// `CLI_OCTAL_PERM`: the mode of directories the installer creates.
pub(super) const DIR_MODE: u32 = 0o755;

/// `snprintf` into a C buffer of `size` bytes: `None` when it would not fit.
pub(super) fn fit<T: AsRef<std::ffi::OsStr>>(text: T, size: usize) -> Option<T> {
    (text.as_ref().len() < size).then_some(text)
}

/// One agent configuration uninstall could not clean.
pub(super) struct Failure {
    agent: String,
    operation: String,
    path: String,
    reason: String,
    detail: String,
}

pub(super) struct Engine<'a> {
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
    /// `g_install_plan`: when set, write sites record their target and
    /// change nothing.
    pub plan: Option<Plan>,
    pub install_errors: u32,
    pub uninstall_errors: u32,
    /// `g_install_hooks`.
    pub hooks: bool,
    /// `g_client_selection`: the validated `--clients` list.
    pub selection: Option<String>,
    failures: Vec<Failure>,
}

fn cut(value: &str, size: usize) -> String {
    let mut end = value.len().min(size - 1);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}

impl<'a> Engine<'a> {
    pub(super) fn new(out: &'a mut dyn Write, err: &'a mut dyn Write) -> Self {
        Self {
            out,
            err,
            plan: None,
            install_errors: 0,
            uninstall_errors: 0,
            hooks: true,
            selection: None,
            failures: Vec::new(),
        }
    }

    pub(super) fn planning(&self) -> bool {
        self.plan.is_some()
    }

    /// `print_hooks_skipped`.
    pub(super) fn print_hooks_skipped(&mut self) {
        say!(self, "  hooks: skipped (install --hooks to enable)");
    }

    /// `plan_record`.
    pub(super) fn plan_record(
        &mut self,
        agent: &str,
        kind: &str,
        path: &(impl AsRef<std::path::Path> + ?Sized),
    ) {
        if let Some(plan) = &mut self.plan {
            plan.record(self.hooks, agent, kind, path);
        }
    }

    /// `agent_uninstall_failures_reset`.
    pub(super) fn failures_reset(&mut self) {
        self.failures.clear();
    }

    /// `agent_uninstall_failures_report`: the closing list of what uninstall
    /// could not clean, printed after the executable and indexes are gone.
    pub(super) fn failures_report(&mut self, dry_run: bool) {
        if self.failures.is_empty() {
            return;
        }
        let _ = writeln!(
            self.err,
            "\nerror: uninstall {} with {} agent configuration(s) left uncleaned:",
            if dry_run {
                "dry-run finished"
            } else {
                "finished"
            },
            self.failures.len()
        );
        for entry in &self.failures {
            let reason = if entry.reason.is_empty() {
                String::new()
            } else {
                format!(" reason={}", entry.reason)
            };
            emit(
                self.err,
                format_args!(
                    "  {} ({}): {}{reason}{}\n",
                    entry.agent, entry.operation, entry.path, entry.detail
                ),
            );
        }
        let _ = writeln!(
            self.err,
            "Remove the codebase-memory-mcp entries from these files by hand."
        );
    }

    /// `record_agent_config_error_with_reason`.
    pub(super) fn record_error_with_reason(
        &mut self,
        uninstalling: bool,
        agent: &str,
        operation: &str,
        path: &(impl AsRef<std::path::Path> + ?Sized),
        reason: Option<&str>,
    ) {
        if uninstalling {
            self.uninstall_errors += 1;
        } else {
            self.install_errors += 1;
        }
        let native = path.as_ref();
        let detail = describe_target(native);
        let path = shown(native).to_string();
        let reason = reason.unwrap_or("");
        let shown_reason = if reason.is_empty() {
            String::new()
        } else {
            format!(" reason={reason}")
        };
        emit(
            self.err,
            format_args!(
                "error: agent_config agent={agent} op={operation} \
                 path={path}{shown_reason}{detail}\n"
            ),
        );
        if uninstalling {
            self.failures.push(Failure {
                agent: cut(agent, 64),
                operation: cut(operation, 48),
                path: match native.to_str() {
                    Some(path) => cut(path, BUF_1K),
                    None => {
                        crate::config_text_edit::shown_within(native, BUF_1K - 1)
                    }
                },
                reason: cut(reason, 160),
                detail,
            });
        }
    }

    /// `record_agent_config_error`.
    pub(super) fn record_error(
        &mut self,
        uninstalling: bool,
        agent: &str,
        operation: &str,
        path: &(impl AsRef<std::path::Path> + ?Sized),
    ) {
        self.record_error_with_reason(
            uninstalling,
            agent,
            operation,
            path,
            None,
        );
    }

    /// `install_generic_agent_config`: the MCP entry and, when given, the
    /// instructions file of one agent. Returns whether the MCP entry went in.
    pub(super) fn install_generic_agent_config(
        &mut self,
        label: &str,
        binary_path: &str,
        config_path: &(impl AsRef<std::path::Path> + ?Sized),
        instr_path: Option<&std::path::Path>,
        dry_run: bool,
        install_mcp: McpEditFn,
    ) -> bool {
        self.install_generic_agent_config_path(
            label,
            binary_path,
            config_path.as_ref(),
            instr_path,
            dry_run,
            install_mcp,
        )
    }

    pub(super) fn install_generic_agent_config_path(
        &mut self,
        label: &str,
        binary_path: &str,
        config_path: &std::path::Path,
        instr_path: Option<&std::path::Path>,
        dry_run: bool,
        install_mcp: impl FnOnce(&str, &std::path::Path) -> AgentEdit,
    ) -> bool {
        let display = shown(&config_path);
        if self.planning() {
            self.plan_record(label, "mcp_config", config_path);
            if let Some(instr_path) = instr_path {
                self.plan_record(label, "instructions", &instr_path);
            }
            return true;
        }
        say!(self, "{label}:");
        let mut mcp_installed = true;
        if !dry_run
            && (!prepare_config_parent_os(config_path.as_os_str())
                || install_mcp(binary_path, config_path) != AgentEdit::Ok)
        {
            mcp_installed = false;
            self.record_error(false, label, "mcp_install", config_path);
        }
        say!(self, "  mcp: {display}");
        if let Some(instr_path) = instr_path {
            if !dry_run
                && (!prepare_config_parent_os(instr_path.as_os_str())
                    || client_config::upsert_instructions_path(
                        instr_path,
                        client_config::AGENT_INSTRUCTIONS,
                    ) != AgentEdit::Ok)
            {
                self.record_error(
                    false,
                    label,
                    "instructions_install",
                    &instr_path,
                );
            }
            say!(self, "  instructions: {}", shown(&instr_path));
        }
        mcp_installed
    }

    /// `install_managed_agent_instructions`.
    pub(super) fn install_managed_agent_instructions(
        &mut self,
        label: &str,
        instructions_path: &(impl AsRef<std::path::Path> + ?Sized),
        dry_run: bool,
    ) {
        self.install_managed_agent_instructions_path(
            label,
            instructions_path.as_ref(),
            dry_run,
        )
    }

    pub(super) fn install_managed_agent_instructions_path(
        &mut self,
        label: &str,
        instructions_path: &std::path::Path,
        dry_run: bool,
    ) {
        let display = shown(&instructions_path);
        if self.planning() {
            self.plan_record(label, "instructions", instructions_path);
            return;
        }
        let mut installed = true;
        if !dry_run
            && (!prepare_config_parent_os(instructions_path.as_os_str())
                || client_config::upsert_instructions_path(
                    instructions_path,
                    client_config::AGENT_INSTRUCTIONS,
                ) != AgentEdit::Ok)
        {
            installed = false;
            self.record_error(
                false,
                label,
                "instructions_install",
                instructions_path,
            );
        }
        if installed {
            say!(self, "  instructions: {display}");
        }
    }

    /// `install_agent_skill`.
    pub(super) fn install_agent_skill(
        &mut self,
        label: &str,
        skills_dir: &(impl AsRef<std::path::Path> + ?Sized),
        force: bool,
        dry_run: bool,
    ) {
        self.install_agent_skill_path(label, skills_dir.as_ref(), force, dry_run)
    }

    pub(super) fn install_agent_skill_path(
        &mut self,
        label: &str,
        skills_dir: &std::path::Path,
        force: bool,
        dry_run: bool,
    ) {
        let mut skill_path = skills_dir.as_os_str().to_owned();
        skill_path.push("/codebase-memory/SKILL.md");
        if skill_path.len() >= BUF_1K {
            return;
        }
        let display = shown(&skill_path);
        if self.planning() {
            self.plan_record(label, "skill", &skill_path);
            return;
        }
        let installed =
            client_config::install_skills_path(skills_dir, force, dry_run);
        say!(self, "  skill: {display} ({installed} installed)");
    }

    /// `install_generated_client_extension`: write a generated extension
    /// module as a marked block, so a module the user keeps there survives.
    pub(super) fn install_generated_client_extension(
        &mut self,
        label: &str,
        path: &std::path::Path,
        binary_path: &str,
        generate: fn(&str) -> Option<String>,
        dry_run: bool,
    ) {
        // A module with content but none of our markers is the user's. Probe
        // before generating so the preview names the refusal. A probe failure
        // falls through to the write, which reports it.
        if text_managed_block_status(
            path,
            crate::clients::ADAPTER_MARKER_START,
            crate::clients::ADAPTER_MARKER_END,
        ) == 1
        {
            if self.planning() {
                return;
            }
            if dry_run {
                say!(
                    self,
                    "  extension: {path} would be skipped — the file there is not ours (no \
                     codebase-memory-mcp markers), so it is left untouched; delete it or add the \
                     markers to let the installer manage it",
                    path = shown(&path)
                );
            } else {
                say!(
                    self,
                    "  extension: {path} left untouched — the file there is not ours (no \
                     codebase-memory-mcp markers)",
                    path = shown(&path)
                );
            }
            return;
        }
        if self.planning() {
            self.plan_record(label, "extension", path);
            return;
        }
        let Some(content) = generate(binary_path) else {
            self.record_error(false, label, "extension_generate", path);
            return;
        };
        let mut installed = true;
        if !dry_run
            && (!prepare_config_parent(path)
                || text_upsert_managed_block(
                    path,
                    crate::clients::ADAPTER_MARKER_START,
                    crate::clients::ADAPTER_MARKER_END,
                    &content,
                ) != 0)
        {
            installed = false;
            self.record_error(false, label, "extension_install", path);
        }
        if installed {
            say!(self, "  extension: {path}", path = shown(&path));
        }
    }

    /// `uninstall_generated_client_extension`: remove only our marked block.
    pub(super) fn uninstall_generated_client_extension(
        &mut self,
        label: &str,
        path: &std::path::Path,
        dry_run: bool,
    ) {
        let before = shared::Before::read(self.uninstall_errors, [path]);
        if !dry_run
            && file_exists(path)
            && text_remove_managed_block(
                path,
                crate::clients::ADAPTER_MARKER_START,
                crate::clients::ADAPTER_MARKER_END,
            ) != 0
        {
            self.record_error(true, label, "extension_uninstall", path);
            return;
        }
        say!(
            self,
            "  extension: {}",
            before.line(self.uninstall_errors, dry_run, "managed block")
        );
    }
}

/// `describe_agent_config_target`: what the target is, from observed facts
/// only, so a refusal can be triaged. Never reports an OS error code.
fn describe_target(path: &std::path::Path) -> String {
    if path.as_os_str().is_empty() {
        return String::new();
    }
    let Ok(info) = std::fs::symlink_metadata(path) else {
        return " (target: does not exist or cannot be inspected)".into();
    };
    let kind = if info.file_type().is_symlink() {
        "symlink"
    } else if info.is_dir() {
        "directory"
    } else if info.is_file() {
        "regular file"
    } else {
        "special file"
    };
    let text = if info.file_type().is_symlink()
        && let Some(refusal) = crate::clients::config_edit_path_refusal(path)
    {
        format!(
            " (target: symlink, {} bytes; not followed: {})",
            info.len(),
            cut(&refusal, 160)
        )
    } else {
        format!(" (target: {kind}, {} bytes)", info.len())
    };
    cut(&text, 160)
}

pub(super) fn append_path(
    base: &std::path::Path,
    suffix: &str,
) -> std::path::PathBuf {
    let mut path = base.as_os_str().to_owned();
    path.push("/");
    path.push(suffix);
    path.into()
}

/// `prepare_config_parent`: create the parent directory of a config file,
/// following symlinks the user owns on the way.
pub(super) fn prepare_config_parent(
    path: &(impl AsRef<std::path::Path> + ?Sized),
) -> bool {
    prepare_config_parent_os(path.as_ref().as_os_str())
}

pub(super) fn prepare_config_parent_os(path: &std::ffi::OsStr) -> bool {
    let bytes = path.as_encoded_bytes();
    if bytes.is_empty() || bytes.len() >= BUF_1K {
        return false;
    }
    match bytes.iter().rposition(|&byte| matches!(byte, b'/' | b'\\')) {
        None => false,
        Some(0) => true,
        Some(slash) => {
            // SAFETY: An ASCII separator is always at an encoded character boundary.
            let parent = unsafe {
                std::ffi::OsStr::from_encoded_bytes_unchecked(&bytes[..slash])
            };
            client_config::mkdirp_path(parent, DIR_MODE)
        }
    }
}

/// `cli_config_follow_begin`: let the config writers follow user-owned
/// symlinked config files under the user's configuration roots.
pub(super) fn config_follow_begin(home: impl AsRef<std::path::Path>) {
    let home = home.as_ref();
    crate::clients::config_edit_path_follow_clear();
    if !home.as_os_str().is_empty() {
        let _ = crate::clients::config_edit_path_follow_add_root(home);
    }
    if let Some(xdg_config) = env("XDG_CONFIG_HOME", usize::MAX)
        && !xdg_config.is_empty()
    {
        let _ = crate::clients::config_edit_path_follow_add_root(
            std::path::Path::new(&xdg_config),
        );
    }
}

#[cfg(all(test, feature = "native-engine-abi"))]
#[path = "additional_agents_pass_test.rs"]
mod additional_agents_pass_test;
#[cfg(all(test, feature = "native-engine-abi"))]
#[path = "cli_agents_pass_test.rs"]
mod cli_agents_pass_test;
#[cfg(all(test, feature = "native-engine-abi"))]
#[path = "codex_skill_pass_test.rs"]
mod codex_skill_pass_test;
#[cfg(all(test, feature = "native-engine-abi"))]
#[path = "editor_agents_pass_test.rs"]
mod editor_agents_pass_test;
#[cfg(all(test, feature = "native-engine-abi"))]
#[path = "multi_client_pass_test.rs"]
mod multi_client_pass_test;
#[cfg(test)]
#[path = "mod_test.rs"]
mod tests;
