#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DetectedAgents {
    pub claude_code: bool,
    pub codex: bool,
    pub gemini: bool,
    pub zed: bool,
    pub opencode: bool,
    pub antigravity: bool,
    pub aider: bool,
    pub kilocode: bool,
    pub vscode: bool,
    pub cursor: bool,
    pub windsurf: bool,
    pub augment: bool,
    pub openclaw: bool,
    pub kiro: bool,
    pub junie: bool,
    pub hermes: bool,
    pub openhands: bool,
    pub cline: bool,
    pub warp: bool,
    pub qwen: bool,
    pub copilot_cli: bool,
    pub factory_droid: bool,
    pub crush: bool,
    pub goose: bool,
    pub mistral_vibe: bool,
    pub grok: bool,
}

pub fn detect_agents(home_dir: &str) -> DetectedAgents {
    todo!()
}

pub fn find_cli(name: &str, home_dir: &str) -> Option<String> {
    todo!()
}

pub fn agent_cli_exists(name: &str, home_dir: &str) -> bool {
    todo!()
}

pub fn claude_config_dir(home_dir: &str) -> String {
    todo!()
}

pub fn claude_user_root(home_dir: &str) -> String {
    todo!()
}

pub fn codex_config_dir(home_dir: &str) -> String {
    todo!()
}

pub fn zed_config_dir(home_dir: &str) -> String {
    todo!()
}

pub fn zed_instructions_path(home_dir: &str) -> String {
    todo!()
}

pub fn kiro_home_dir(home_dir: &str) -> String {
    todo!()
}

pub fn hermes_home_dir(home_dir: &str) -> String {
    todo!()
}

pub fn qwen_home_dir(home_dir: &str) -> String {
    todo!()
}

pub fn cline_root_dir(home_dir: &str) -> String {
    todo!()
}

pub fn cline_data_dir(home_dir: &str) -> String {
    todo!()
}

pub fn opencode_config_path(home_dir: &str) -> String {
    todo!()
}

pub fn copilot_config_dir(home_dir: &str) -> String {
    todo!()
}

pub fn crush_config_path(home_dir: &str) -> String {
    todo!()
}

pub fn goose_config_dir(home_dir: &str) -> String {
    todo!()
}

pub fn vibe_config_dir(home_dir: &str) -> String {
    todo!()
}

pub fn grok_config_dir(home_dir: &str) -> String {
    todo!()
}

pub fn openclaw_internal_home(home_dir: &str) -> Option<String> {
    todo!()
}

pub fn openclaw_state_dir(home_dir: &str) -> Option<String> {
    todo!()
}

pub fn openclaw_config_path(home_dir: &str) -> Option<String> {
    todo!()
}

pub fn openclaw_workspace_path(
    home_dir: &str,
    config_path: &str,
) -> Option<String> {
    todo!()
}

pub fn expand_user_path(home_dir: &str, value: &str) -> Option<String> {
    todo!()
}
