//! Skill, instruction and legacy profile text embedded in the binary.

/// One installable skill: its directory name and `SKILL.md` content.
pub struct Skill {
    pub name: &'static str,
    pub content: &'static str,
}

pub const SKILL_COUNT: usize = 1;

/// `cbm_get_skills`.
pub fn skills() -> &'static [Skill; SKILL_COUNT] {
    todo!()
}

/// Skill payloads shipped by earlier releases, oldest first.
pub fn released_skill_contents() -> &'static [&'static str; 4] {
    todo!()
}

/// Skill directories from before the skills were merged into one.
pub const OLD_SKILL_NAMES: [&str; 4] = [
    "codebase-memory-exploring",
    "codebase-memory-tracing",
    "codebase-memory-quality",
    "codebase-memory-reference",
];

/// `cbm_get_codex_instructions`.
pub const CODEX_INSTRUCTIONS: &str = "For structural codebase exploration, use the installed `codebase-memory` skill.\n";

/// `cbm_get_agent_instructions`.
pub fn agent_instructions() -> &'static str {
    todo!()
}

/// `cbm_get_aider_instructions`.
pub fn aider_instructions() -> &'static str {
    todo!()
}

/// Context file content for Crush, whose task agent has no MCP access.
pub fn crush_context() -> &'static str {
    todo!()
}

/// Clients with a fixed legacy verify-agent profile.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LegacyVerifyAgent {
    Augment,
    Gemini,
    Claude,
    Codex,
    Cursor,
    Qwen,
    Copilot,
    OpenCode,
    Kilo,
    Vibe,
    VibePrompt,
    Junie,
    Qoder,
    Rovo,
    CodeBuddy,
    Factory,
    Pochi,
    Omp,
}

/// The `legacy_*_verify_agent_content` text for a client.
pub fn legacy_verify_agent_content(agent: LegacyVerifyAgent) -> &'static str {
    let _ = agent;
    todo!()
}

/// `cbm_build_legacy_kiro_verify_agent_content`. `None` for an empty path.
pub fn legacy_kiro_verify_agent_content(binary_path: &str) -> Option<String> {
    let _ = binary_path;
    todo!()
}
