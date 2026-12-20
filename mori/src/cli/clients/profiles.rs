#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum GraphTier {
    Scout,
    Verify,
    Audit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum GraphAccess {
    Direct,
    Handoff,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum GraphDialect {
    Claude,
    Codex,
    Gemini,
    Qwen,
    Copilot,
    Opencode,
    Kilo,
    Kiro,
    Junie,
    Qoder,
    Codebuddy,
    Factory,
    Vibe,
    Augment,
    Cursor,
    Rovo,
    Pochi,
    Omp,
    Grok,
}

pub fn graph_tier_slug(tier: GraphTier) -> &'static str {
    todo!()
}

pub fn graph_tier_display_name(tier: GraphTier) -> &'static str {
    todo!()
}

pub fn graph_dialect_direct_capable(dialect: GraphDialect) -> bool {
    todo!()
}

pub fn render_graph_profile(
    dialect: GraphDialect,
    tier: GraphTier,
    access: GraphAccess,
    binary_path: Option<&str>,
) -> Option<String> {
    todo!()
}

pub fn render_graph_profile_legacy(
    dialect: GraphDialect,
    tier: GraphTier,
    access: GraphAccess,
    binary_path: Option<&str>,
) -> Option<String> {
    todo!()
}

pub fn render_graph_profile_codex_rc1(tier: GraphTier) -> Option<String> {
    todo!()
}

pub fn render_graph_profile_opencode_v0108(
    tier: GraphTier,
    access: GraphAccess,
) -> Option<String> {
    todo!()
}

pub fn render_graph_prompt(tier: GraphTier, access: GraphAccess) -> String {
    todo!()
}

pub fn render_graph_prompt_legacy(
    tier: GraphTier,
    access: GraphAccess,
) -> String {
    todo!()
}
