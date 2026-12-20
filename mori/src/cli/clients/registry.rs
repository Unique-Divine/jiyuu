#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum AgentClientId {
    Qoder,
    Kimi,
    GitlabDuo,
    RovoDev,
    Amp,
    Devin,
    Tabnine,
    Continue,
    VisualStudio,
    Trae,
    RooCode,
    AmazonQ,
    Codebuddy,
    IbmBobIde,
    IbmBobShell,
    Pochi,
    Pi,
    SourcegraphCody,
    Omp,
    Agentty,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum AgentStability {
    Stable,
    Conditional,
    OptIn,
}

pub const CAP_MCP: u32 = 1 << 0;
pub const CAP_INSTRUCTIONS: u32 = 1 << 1;
pub const CAP_SKILL: u32 = 1 << 2;
pub const CAP_AGENT: u32 = 1 << 3;
pub const CAP_HOOK: u32 = 1 << 4;
pub const CAP_PLUGIN: u32 = 1 << 5;

pub type AgentEditFn = fn(AgentClientId, &str, &str) -> AgentEdit;
pub struct AgentClientProfile {
    pub id: AgentClientId,
    pub stable_id: &'static str,
    pub display_name: &'static str,
    pub stability: AgentStability,
    pub capabilities: u32,
    pub detection_command: Option<&'static str>,
    pub install_mcp: Option<AgentEditFn>,
    pub remove_mcp: Option<AgentEditFn>,
}

#[derive(Default)]
pub struct ResolveOptions<'a> {
    pub home_dir: &'a str,
    pub xdg_config_home: Option<&'a str>,
    pub appdata_dir: Option<&'a str>,
    pub glab_config_dir: Option<&'a str>,
    pub kimi_code_home: Option<&'a str>,
    pub continue_config_path: Option<&'a str>,
    pub trae_config_path: Option<&'a str>,
    pub roo_config_path: Option<&'a str>,
    pub cody_config_path: Option<&'a str>,
    pub omp_agent_dir: Option<&'a str>,
    pub agentty_mcp_config: Option<&'a str>,

    pub is_windows: bool,
    pub path_exists: Option<&'a dyn Fn(&str) -> bool>,
    pub command_exists: Option<&'a dyn Fn(&str) -> bool>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResolveError;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum AgentEdit {
    Error = -1,
    Ok = 0,
    Foreign = 1,
    NotApplicable = 2,
}

pub fn agent_client_count() -> usize {
    todo!()
}

pub fn agent_client_at(index: usize) -> Option<&'static AgentClientProfile> {
    todo!()
}

pub fn agent_client_by_id(id: AgentClientId) -> &'static AgentClientProfile {
    todo!()
}

pub fn agent_client_by_stable_id(
    stable_id: &str,
) -> Option<&'static AgentClientProfile> {
    todo!()
}

pub fn agent_client_resolve_path(
    id: AgentClientId,
    options: &ResolveOptions<'_>,
) -> Result<Option<String>, ResolveError> {
    todo!()
}

pub fn agent_client_detect(
    id: AgentClientId,
    options: &ResolveOptions<'_>,
) -> bool {
    todo!()
}

pub fn agent_client_cleanup_candidate(
    id: AgentClientId,
    options: &ResolveOptions<'_>,
) -> bool {
    todo!()
}

pub fn agent_client_install_mcp(
    id: AgentClientId,
    config_path: &str,
    binary_path: &str,
) -> AgentEdit {
    todo!()
}

pub fn agent_client_remove_mcp(
    id: AgentClientId,
    config_path: &str,
    binary_path: &str,
) -> AgentEdit {
    todo!()
}
