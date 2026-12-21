//! One install or uninstall pass over every detected client, and the
//! install plan receipt.

use super::registry::RegistryContext;
use super::selection::CLIENTS;
use super::shared::ClaudeEnv;
use super::{Engine, config_follow_begin, say};
use crate::clients::{
    DetectedAgents, agent_client_at, agent_client_count, agent_client_detect,
    config_edit_path_follow_clear, detect_agents, take_unaddressable,
};
use crate::hooks;
use crate::install::plan::Plan;

/// Names in the "Detected agents:" line, in `CLIENTS` order.
const SUMMARY_NAMES: [&str; 26] = [
    "Claude-Code",
    "Codex",
    "Gemini-CLI",
    "Zed",
    "OpenCode",
    "Antigravity",
    "Aider",
    "KiloCode",
    "VS-Code",
    "Cursor",
    "Windsurf",
    "Augment-Auggie",
    "OpenClaw",
    "Kiro",
    "Junie",
    "Hermes",
    "OpenHands",
    "Cline",
    "Warp",
    "Qwen-Code",
    "Copilot-CLI",
    "Factory-Droid",
    "Crush",
    "Goose",
    "Mistral-Vibe",
    "Grok-Build",
];

/// Names in the plan receipt's `agents_detected`, in `CLIENTS` order.
const RECEIPT_NAMES: [&str; 26] = [
    "claude-code",
    "codex",
    "gemini",
    "zed",
    "opencode",
    "antigravity",
    "aider",
    "kilocode",
    "vscode",
    "cursor",
    "windsurf",
    "augment-auggie",
    "openclaw",
    "kiro",
    "junie",
    "hermes",
    "openhands",
    "cline",
    "warp",
    "qwen",
    "copilot-cli",
    "factory-droid",
    "crush",
    "goose",
    "mistral-vibe",
    "grok",
];

/// The names of the detected clients, picked from a table in `CLIENTS` order.
fn detected_names(
    agents: &DetectedAgents,
    names: [&'static str; 26],
) -> Vec<&'static str> {
    let mut agents = *agents;
    CLIENTS
        .iter()
        .zip(names)
        .filter(|((_, field, _), _)| *field(&mut agents))
        .map(|(_, name)| name)
        .collect()
}

impl Engine<'_> {
    /// `print_detected_agents`.
    fn print_detected_agents(&mut self, agents: &DetectedAgents, home: &str) {
        let _ = write!(self.out, "Detected agents:");
        let names = detected_names(agents, SUMMARY_NAMES);
        for name in &names {
            let _ = write!(self.out, " {name}");
        }
        let mut any = !names.is_empty();
        self.print_detected_registry_agents(home, &mut any);
        if !any {
            let _ = write!(self.out, " (none)");
        }
        say!(self, "\n");
    }

    /// Reports and drops each agent whose configured path is not UTF-8, so
    /// no block edits the fallback location in its place.
    fn skip_unaddressable(
        &mut self,
        uninstalling: bool,
        home: &str,
        agents: &mut DetectedAgents,
    ) {
        for name in take_unaddressable(home, agents) {
            if agents.vscode && name == "Copilot CLI" {
                // The shared Copilot context pass reports this same path.
                continue;
            }
            self.addressable::<String>(uninstalling, name, None);
        }
    }

    /// Passes on a resolved agent path. `None` is a path that is not UTF-8:
    /// it is reported here and the caller skips the block that needs it.
    pub(super) fn addressable<T>(
        &mut self,
        uninstalling: bool,
        agent: &str,
        path: Option<T>,
    ) -> Option<T> {
        if path.is_none() {
            self.record_error_with_reason(
                uninstalling,
                agent,
                "resolve_path",
                "",
                Some("path_not_utf8"),
            );
        }
        path
    }

    /// `cbm_install_agent_configs`. Returns false when a client could not be
    /// configured or `--clients` named an unknown one.
    pub(in crate::install) fn install_agent_configs(
        &mut self,
        home: &str,
        binary_path: &str,
        force: bool,
        dry_run: bool,
    ) -> bool {
        self.install_errors = 0;
        let mut agents = detect_agents(home);
        if let Some(selection) = self.selection.clone()
            && !self.apply_selection(&selection, &mut agents)
        {
            return false;
        }
        self.skip_unaddressable(false, home, &mut agents);
        config_follow_begin(home);
        if !self.planning() {
            self.print_detected_agents(&agents, home);
        }
        if agents.claude_code {
            self.install_claude_code_config(home, binary_path, force, dry_run);
        }
        self.install_cli_agent_configs(
            &agents,
            home,
            binary_path,
            force,
            dry_run,
        );
        self.install_editor_agent_configs(
            &agents,
            home,
            binary_path,
            force,
            dry_run,
        );
        self.install_additional_agent_configs(
            &agents,
            home,
            binary_path,
            force,
            dry_run,
        );
        let inherit_claude_session = agents.claude_code
            && !dry_run
            && hooks::has_complete_claude_session_hooks(
                &ClaudeEnv::read().context(),
                home,
                Some(binary_path),
            );
        self.install_agent_client_registry(
            home,
            binary_path,
            inherit_claude_session,
            force,
            dry_run,
        );
        config_edit_path_follow_clear();
        self.install_errors == 0
    }

    /// The agent half of `cli_uninstall_activate`: clean every client's
    /// configuration. Failures are collected, never a gate.
    pub(in crate::install) fn uninstall_agent_configs(
        &mut self,
        agents: &DetectedAgents,
        home: &str,
        bin_path: &str,
        dry_run: bool,
    ) {
        let mut agents = *agents;
        self.skip_unaddressable(true, home, &mut agents);
        let agents = &agents;
        config_follow_begin(home);
        if agents.claude_code {
            self.uninstall_claude_code(home, bin_path, dry_run);
        }
        self.uninstall_cli_agents(agents, home, dry_run);
        self.uninstall_editor_agents(agents, home, dry_run);
        self.uninstall_additional_agents(agents, home, dry_run);
        self.uninstall_agent_client_registry(home, dry_run);
        config_edit_path_follow_clear();
    }

    /// `cbm_build_install_plan_json_options`: the `agent.install.plan.v1`
    /// receipt. It runs the real install pass with writes off, so the list
    /// cannot drift from what install does.
    pub(in crate::install) fn install_plan_json(
        &mut self,
        home: &str,
        binary_path: &str,
        skip_config: bool,
    ) -> Option<String> {
        let mut plan = Plan::default();
        if !skip_config {
            self.plan = Some(plan);
            self.install_agent_configs(home, binary_path, false, true);
            plan = self.plan.take().unwrap_or_default();
        }
        let mut detected = detect_agents(home);
        take_unaddressable(home, &mut detected);
        let mut agents = detected_names(&detected, RECEIPT_NAMES);
        let registry = RegistryContext::init(home);
        let options = registry.options();
        agents.extend(
            (0..agent_client_count())
                .filter_map(agent_client_at)
                .filter(|profile| agent_client_detect(profile.id, &options))
                .map(|profile| profile.stable_id),
        );
        plan.json(&agents).ok()
    }
}

#[cfg(test)]
#[path = "run_test.rs"]
mod tests;
