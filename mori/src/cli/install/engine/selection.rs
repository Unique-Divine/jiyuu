//! `--clients`: the tokens a run may name and how they narrow detection.

use std::io::Write;

use super::{BUF_1K, Engine};
use crate::clients::{
    AgentClientId, DetectedAgents, agent_client_at, agent_client_by_id,
    agent_client_by_stable_id, agent_client_count,
};

type Field = fn(&mut DetectedAgents) -> &mut bool;

/// `CLI_CLIENTS`: token, detection flag, display name.
pub(in crate::install) const CLIENTS: [(&str, Field, &str); 26] = [
    ("claude", |a| &mut a.claude_code, "Claude Code"),
    ("codex", |a| &mut a.codex, "Codex"),
    ("gemini", |a| &mut a.gemini, "Gemini"),
    ("zed", |a| &mut a.zed, "Zed"),
    ("opencode", |a| &mut a.opencode, "OpenCode"),
    ("antigravity", |a| &mut a.antigravity, "Antigravity"),
    ("aider", |a| &mut a.aider, "Aider"),
    ("kilocode", |a| &mut a.kilocode, "Kilo Code"),
    ("vscode", |a| &mut a.vscode, "VS Code"),
    ("cursor", |a| &mut a.cursor, "Cursor"),
    ("windsurf", |a| &mut a.windsurf, "Windsurf"),
    ("augment", |a| &mut a.augment, "Augment"),
    ("openclaw", |a| &mut a.openclaw, "OpenClaw"),
    ("kiro", |a| &mut a.kiro, "Kiro"),
    ("junie", |a| &mut a.junie, "Junie"),
    ("hermes", |a| &mut a.hermes, "Hermes"),
    ("openhands", |a| &mut a.openhands, "OpenHands"),
    ("cline", |a| &mut a.cline, "Cline"),
    ("warp", |a| &mut a.warp, "Warp"),
    ("qwen", |a| &mut a.qwen, "Qwen"),
    ("copilot-cli", |a| &mut a.copilot_cli, "Copilot CLI"),
    ("factory-droid", |a| &mut a.factory_droid, "Factory Droid"),
    ("crush", |a| &mut a.crush, "Crush"),
    ("goose", |a| &mut a.goose, "Goose"),
    ("mistral-vibe", |a| &mut a.mistral_vibe, "Mistral Vibe"),
    ("grok", |a| &mut a.grok, "Grok Build"),
];

/// The `CLIENTS` tokens as C strings, for the C test accessors.
pub(in crate::install) const CLIENT_TOKENS: [&std::ffi::CStr; 26] = [
    c"claude",
    c"codex",
    c"gemini",
    c"zed",
    c"opencode",
    c"antigravity",
    c"aider",
    c"kilocode",
    c"vscode",
    c"cursor",
    c"windsurf",
    c"augment",
    c"openclaw",
    c"kiro",
    c"junie",
    c"hermes",
    c"openhands",
    c"cline",
    c"warp",
    c"qwen",
    c"copilot-cli",
    c"factory-droid",
    c"crush",
    c"goose",
    c"mistral-vibe",
    c"grok",
];

/// The tokens of a spec as the C read them: cut to its 1 KiB buffer, split
/// on commas, spaces trimmed, empty pieces between commas skipped.
fn tokens(spec: &str) -> impl Iterator<Item = &str> {
    let mut end = spec.len().min(BUF_1K - 1);
    while !spec.is_char_boundary(end) {
        end -= 1;
    }
    spec[..end]
        .split(',')
        .filter(|piece| !piece.is_empty())
        .map(|piece| piece.trim_matches(' '))
}

/// `cli_clients_print_list`.
pub(in crate::install) fn print_list(out: &mut dyn Write) {
    let _ = writeln!(out, "Available --clients tokens:");
    for (token, _, display) in CLIENTS {
        let _ = writeln!(out, "  {token:<16} {display}");
    }
    for profile in (0..agent_client_count()).filter_map(agent_client_at) {
        let _ = writeln!(
            out,
            "  {:<16} {}",
            profile.stable_id, profile.display_name
        );
    }
    let _ = write!(
        out,
        "\nExample: --clients=claude,codex\n\
         Omit --clients to configure every detected client.\n"
    );
}

/// `cli_clients_spec_contains`.
fn spec_contains(spec: &str, wanted: &str) -> bool {
    tokens(spec).any(|token| token == wanted)
}

impl Engine<'_> {
    /// `cli_clients_selects_registry_client` on the run's `--clients` list.
    /// False when no list was given; callers test `self.selection` first.
    pub(in crate::install) fn selects_registry_client(
        &self,
        id: AgentClientId,
    ) -> bool {
        spec_contains(
            self.selection.as_deref().unwrap_or(""),
            agent_client_by_id(id).stable_id,
        )
    }

    /// `cli_clients_apply_selection`: clear every detection flag the list
    /// does not name. An unknown token prints the vocabulary and fails, so a
    /// typo is never read as "that client was not installed".
    pub(in crate::install) fn apply_selection(
        &mut self,
        spec: &str,
        detected: &mut DetectedAgents,
    ) -> bool {
        let mut wanted = [false; CLIENTS.len()];
        for token in tokens(spec).filter(|token| !token.is_empty()) {
            let known = CLIENTS.iter().position(|(name, ..)| *name == token);
            match known {
                Some(index) => wanted[index] = true,
                None if agent_client_by_stable_id(token).is_some() => {}
                None => {
                    let _ =
                        writeln!(self.err, "error: unknown client: {token}\n");
                    print_list(self.err);
                    return false;
                }
            }
        }
        for ((_, field, _), wanted) in CLIENTS.iter().zip(wanted) {
            if !wanted {
                *field(detected) = false;
            }
        }
        true
    }
}

#[cfg(test)]
#[path = "selection_test.rs"]
mod tests;
