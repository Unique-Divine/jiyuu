use std::ffi::{OsStr, OsString};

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

pub type AgentEditFn = fn(AgentClientId, &OsStr, &str) -> AgentEdit;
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
    pub xdg_config_home: Option<&'a OsStr>,
    pub appdata_dir: Option<&'a OsStr>,
    pub glab_config_dir: Option<&'a OsStr>,
    pub kimi_code_home: Option<&'a OsStr>,
    pub continue_config_path: Option<&'a OsStr>,
    pub trae_config_path: Option<&'a OsStr>,
    pub roo_config_path: Option<&'a OsStr>,
    pub cody_config_path: Option<&'a OsStr>,
    pub omp_agent_dir: Option<&'a OsStr>,
    pub agentty_mcp_config: Option<&'a OsStr>,

    pub is_windows: bool,
    pub path_exists: Option<&'a dyn Fn(&OsStr) -> bool>,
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

static PROFILES: [AgentClientProfile; 20] = [
    AgentClientProfile {
        id: AgentClientId::Qoder,
        stable_id: "qoder",
        display_name: "Qoder CLI",
        stability: AgentStability::Stable,
        capabilities: CAP_MCP | CAP_SKILL | CAP_AGENT | CAP_HOOK,
        detection_command: Some("qodercli"),
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
    AgentClientProfile {
        id: AgentClientId::Kimi,
        stable_id: "kimi",
        display_name: "Kimi Code CLI",
        stability: AgentStability::Stable,
        capabilities: CAP_MCP | CAP_INSTRUCTIONS | CAP_SKILL | CAP_HOOK,
        detection_command: Some("kimi"),
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
    AgentClientProfile {
        id: AgentClientId::GitlabDuo,
        stable_id: "gitlab-duo",
        display_name: "GitLab Duo CLI",
        stability: AgentStability::Stable,
        capabilities: CAP_MCP | CAP_HOOK,
        detection_command: Some("duo"),
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
    AgentClientProfile {
        id: AgentClientId::RovoDev,
        stable_id: "rovo-dev",
        display_name: "Rovo Dev CLI",
        stability: AgentStability::Stable,
        capabilities: CAP_MCP | CAP_INSTRUCTIONS | CAP_SKILL | CAP_AGENT,
        detection_command: Some("rovodev"),
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
    AgentClientProfile {
        id: AgentClientId::Amp,
        stable_id: "amp",
        display_name: "Amp",
        stability: AgentStability::Stable,
        capabilities: CAP_MCP | CAP_INSTRUCTIONS | CAP_SKILL,
        detection_command: Some("amp"),
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
    AgentClientProfile {
        id: AgentClientId::Devin,
        stable_id: "devin",
        display_name: "Devin CLI / Local",
        stability: AgentStability::Stable,
        capabilities: CAP_MCP | CAP_INSTRUCTIONS | CAP_SKILL | CAP_HOOK,
        detection_command: Some("devin"),
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
    AgentClientProfile {
        id: AgentClientId::Tabnine,
        stable_id: "tabnine",
        display_name: "Tabnine",
        stability: AgentStability::Stable,
        capabilities: CAP_MCP,
        detection_command: Some("tabnine"),
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
    AgentClientProfile {
        id: AgentClientId::Continue,
        stable_id: "continue",
        display_name: "Continue / cn",
        stability: AgentStability::Conditional,
        capabilities: CAP_MCP,
        detection_command: Some("cn"),
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
    AgentClientProfile {
        id: AgentClientId::VisualStudio,
        stable_id: "visual-studio",
        display_name: "Visual Studio",
        stability: AgentStability::Conditional,
        capabilities: CAP_MCP,
        detection_command: Some("devenv"),
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
    AgentClientProfile {
        id: AgentClientId::Trae,
        stable_id: "trae",
        display_name: "TRAE",
        stability: AgentStability::Conditional,
        capabilities: CAP_MCP,
        detection_command: None,
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
    AgentClientProfile {
        id: AgentClientId::RooCode,
        stable_id: "roo-code",
        display_name: "Roo Code",
        stability: AgentStability::Conditional,
        capabilities: CAP_MCP,
        detection_command: None,
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
    AgentClientProfile {
        id: AgentClientId::AmazonQ,
        stable_id: "amazon-q",
        display_name: "Amazon Q Developer IDE",
        stability: AgentStability::Stable,
        capabilities: CAP_MCP,
        detection_command: None,
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
    AgentClientProfile {
        id: AgentClientId::Codebuddy,
        stable_id: "codebuddy",
        display_name: "CodeBuddy Code CLI",
        stability: AgentStability::Stable,
        capabilities: CAP_MCP | CAP_INSTRUCTIONS | CAP_SKILL | CAP_AGENT,
        detection_command: Some("codebuddy"),
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
    AgentClientProfile {
        id: AgentClientId::IbmBobIde,
        stable_id: "ibm-bob-ide",
        display_name: "IBM Bob IDE",
        stability: AgentStability::Conditional,
        capabilities: CAP_MCP | CAP_INSTRUCTIONS | CAP_SKILL,
        detection_command: None,
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
    AgentClientProfile {
        id: AgentClientId::IbmBobShell,
        stable_id: "ibm-bob-shell",
        display_name: "IBM Bob Shell",
        stability: AgentStability::Stable,
        capabilities: CAP_MCP | CAP_INSTRUCTIONS,
        detection_command: Some("bob"),
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
    AgentClientProfile {
        id: AgentClientId::Pochi,
        stable_id: "pochi",
        display_name: "Pochi",
        stability: AgentStability::Stable,
        capabilities: CAP_MCP | CAP_INSTRUCTIONS | CAP_SKILL | CAP_AGENT,
        detection_command: Some("pochi"),
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
    AgentClientProfile {
        id: AgentClientId::Pi,
        stable_id: "pi",
        display_name: "Pi",
        stability: AgentStability::Stable,
        capabilities: CAP_INSTRUCTIONS | CAP_SKILL,
        detection_command: Some("pi"),
        install_mcp: None,
        remove_mcp: None,
    },
    AgentClientProfile {
        id: AgentClientId::SourcegraphCody,
        stable_id: "sourcegraph-cody",
        display_name: "Sourcegraph Cody",
        stability: AgentStability::OptIn,
        capabilities: CAP_MCP,
        detection_command: None,
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
    AgentClientProfile {
        id: AgentClientId::Omp,
        stable_id: "omp",
        display_name: "Oh My Pi (omp)",
        stability: AgentStability::Stable,
        capabilities: CAP_MCP | CAP_SKILL | CAP_AGENT,
        detection_command: Some("omp"),
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
    AgentClientProfile {
        id: AgentClientId::Agentty,
        stable_id: "agentty",
        display_name: "agentty",
        stability: AgentStability::Stable,
        capabilities: CAP_MCP | CAP_SKILL,
        detection_command: Some("agentty"),
        install_mcp: Some(agent_client_install_mcp_path),
        remove_mcp: Some(agent_client_remove_mcp_path),
    },
];

pub fn agent_client_count() -> usize {
    PROFILES.len()
}

pub fn agent_client_at(index: usize) -> Option<&'static AgentClientProfile> {
    PROFILES.get(index)
}

pub fn agent_client_by_id(id: AgentClientId) -> &'static AgentClientProfile {
    &PROFILES[id as usize]
}

pub fn agent_client_by_stable_id(
    stable_id: &str,
) -> Option<&'static AgentClientProfile> {
    PROFILES
        .iter()
        .find(|profile| profile.stable_id == stable_id)
}

fn present(value: Option<&OsStr>) -> Option<&OsStr> {
    value.filter(|value| !value.is_empty())
}

fn join(base: &OsStr, suffix: &str) -> OsString {
    let mut path = base.to_owned();
    if !matches!(base.as_encoded_bytes().last(), Some(b'/' | b'\\')) {
        path.push("/");
    }
    path.push(suffix);
    path
}

impl ResolveOptions<'_> {
    fn exists(&self, path: &OsStr) -> bool {
        self.path_exists.map_or_else(
            || {
                #[cfg(windows)]
                {
                    std::path::Path::new(path).symlink_metadata().is_ok()
                }
                #[cfg(unix)]
                {
                    std::path::Path::new(path).exists()
                }
            },
            |probe| probe(path),
        )
    }

    fn home(&self, suffix: &str) -> OsString {
        if self.home_dir.is_empty() {
            OsString::new()
        } else {
            join(self.home_dir.as_ref(), suffix)
        }
    }

    fn glab(&self, suffix: &str) -> OsString {
        if let Some(root) = present(self.glab_config_dir) {
            join(root, &format!("duo{suffix}"))
        } else if let Some(root) =
            present(self.appdata_dir).filter(|_| self.is_windows)
        {
            join(root, &format!("GitLab/duo{suffix}"))
        } else if let Some(root) = present(self.xdg_config_home) {
            join(root, &format!("gitlab/duo{suffix}"))
        } else {
            self.home(&format!(".gitlab/duo{suffix}"))
        }
    }

    fn devin(&self, suffix: &str) -> OsString {
        if let Some(root) = present(self.appdata_dir).filter(|_| self.is_windows)
        {
            join(root, &format!("devin{suffix}"))
        } else {
            self.home(&format!(".config/devin{suffix}"))
        }
    }

    fn first_existing(&self, paths: &[&str]) -> Result<OsString, ResolveError> {
        let paths: Vec<_> =
            paths.iter().map(|suffix| self.home(suffix)).collect();
        if paths.iter().any(|path| path.len() >= 1024) {
            return Err(ResolveError);
        }
        Ok(paths
            .iter()
            .find(|path| self.exists(path))
            .unwrap_or(&paths[0])
            .clone())
    }

    fn explicit(&self, path: Option<&OsStr>) -> Option<OsString> {
        present(path)
            .filter(|path| self.exists(path))
            .map(OsStr::to_owned)
    }
}

/// Resolve within the installer's 1024-byte path buffer.
pub fn agent_client_resolve_path(
    id: AgentClientId,
    options: &ResolveOptions<'_>,
) -> Result<Option<String>, ResolveError> {
    agent_client_resolve_path_native(id, options)?
        .map(|path| path.into_string().map_err(|_| ResolveError))
        .transpose()
}

pub fn agent_client_resolve_path_native(
    id: AgentClientId,
    options: &ResolveOptions<'_>,
) -> Result<Option<OsString>, ResolveError> {
    let path = resolve_path(id, options)?;
    if path.as_ref().is_some_and(|path| path.len() >= 1024) {
        return Err(ResolveError);
    }
    Ok(path)
}

fn resolve_path(
    id: AgentClientId,
    options: &ResolveOptions<'_>,
) -> Result<Option<OsString>, ResolveError> {
    use AgentClientId::*;
    let o = options;
    if o.home_dir.is_empty() {
        return Err(ResolveError);
    }
    let path = match id {
        Qoder => o.home(".qoder/settings.json"),
        Kimi => present(o.kimi_code_home).map_or_else(
            || o.home(".kimi-code/mcp.json"),
            |root| join(root, "mcp.json"),
        ),
        GitlabDuo => o.glab("/mcp.json"),
        RovoDev => {
            let config = o.home(".rovodev/config.yml");
            if config.len() >= 1024 {
                return Err(ResolveError);
            }
            if o.exists(&config)
                && let Some(path) = rovo_override(&config, o)?
            {
                return Ok(Some(path));
            }
            o.first_existing(&[".rovodev/mcp.json", ".rovodev/mcp_config.json"])?
        }
        Amp => o.home(".config/agents/skills/codebase-memory/mcp.json"),
        Devin => o.devin("/config.json"),
        Tabnine => o.home(".tabnine/mcp_servers.json"),
        Continue => {
            if present(o.continue_config_path).is_some() {
                return Ok(o.explicit(o.continue_config_path));
            }
            let path = o.home(".continue/config.yaml");
            if path.len() >= 1024 {
                return Err(ResolveError);
            }
            return Ok(o.exists(&path).then_some(path));
        }
        VisualStudio if o.is_windows => o.home(".mcp.json"),
        VisualStudio | Pi => return Ok(None),
        Trae => return Ok(o.explicit(o.trae_config_path)),
        RooCode => return Ok(o.explicit(o.roo_config_path)),
        SourcegraphCody => return Ok(o.explicit(o.cody_config_path)),
        AmazonQ => o.first_existing(&[
            ".aws/amazonq/default.json",
            ".aws/amazonq/agents/default.json",
            ".aws/amazonq/mcp.json",
        ])?,
        Codebuddy => o.first_existing(&[
            ".codebuddy/.mcp.json",
            ".codebuddy/mcp.json",
            ".codebuddy.json",
        ])?,
        IbmBobIde => o.home(".bob/mcp.json"),
        IbmBobShell => o.home(".bob/mcp_settings.json"),
        Pochi => o.home(".pochi/config.jsonc"),
        Omp => present(o.omp_agent_dir).map_or_else(
            || o.home(".omp/agent/mcp.json"),
            |root| join(root, "mcp.json"),
        ),
        Agentty => present(o.agentty_mcp_config)
            .map_or_else(|| o.home(".agentty/mcp.json"), OsStr::to_owned),
    };
    Ok(Some(path))
}

fn marker_path(id: AgentClientId, o: &ResolveOptions<'_>) -> Option<OsString> {
    use AgentClientId::*;
    Some(match id {
        Qoder => o.home(".qoder"),
        Kimi => present(o.kimi_code_home)
            .map_or_else(|| o.home(".kimi-code"), OsStr::to_owned),
        GitlabDuo => o.glab(""),
        RovoDev => o.home(".rovodev"),
        Amp => o.home(".config/amp"),
        Devin => o.devin(""),
        Tabnine => o.home(".tabnine"),
        AmazonQ => o.home(".aws/amazonq"),
        Codebuddy => o.home(".codebuddy"),
        IbmBobIde => o.home(".bob/mcp.json"),
        Pochi => o.home(".pochi"),
        Omp => present(o.omp_agent_dir)
            .map_or_else(|| o.home(".omp/agent"), OsStr::to_owned),
        Pi => o.home(".pi/agent"),
        Agentty => o.home(".agentty"),
        _ => return None,
    })
}

fn resolved_exists(id: AgentClientId, options: &ResolveOptions<'_>) -> bool {
    agent_client_resolve_path_native(id, options)
        .ok()
        .flatten()
        .is_some_and(|path| {
            !path.is_empty() && path.len() < 1024 && options.exists(&path)
        })
}

pub fn agent_client_detect(
    id: AgentClientId,
    options: &ResolveOptions<'_>,
) -> bool {
    use AgentClientId::*;
    let detected = resolved_exists(id, options);
    if matches!(id, Continue | Trae | RooCode | SourcegraphCody) {
        return detected;
    }
    let command_exists = || {
        agent_client_by_id(id)
            .detection_command
            .zip(options.command_exists)
            .is_some_and(|(command, probe)| probe(command))
    };
    if id == VisualStudio {
        return options.is_windows && command_exists();
    }
    marker_path(id, options).is_some_and(|path| {
        !path.is_empty() && path.len() < 1024 && options.exists(&path)
    }) || detected
        || command_exists()
}

pub fn agent_client_cleanup_candidate(
    id: AgentClientId,
    options: &ResolveOptions<'_>,
) -> bool {
    agent_client_detect(id, options)
        || (id == AgentClientId::VisualStudio
            && options.is_windows
            && resolved_exists(id, options))
}

pub fn agent_client_install_mcp(
    id: AgentClientId,
    config_path: &str,
    binary_path: &str,
) -> AgentEdit {
    agent_client_install_mcp_path(id, config_path.as_ref(), binary_path)
}

pub fn agent_client_install_mcp_path(
    id: AgentClientId,
    config_path: &OsStr,
    binary_path: &str,
) -> AgentEdit {
    super::registry_edit::edit(id, config_path, binary_path, false)
}

pub fn agent_client_remove_mcp(
    id: AgentClientId,
    config_path: &str,
    binary_path: &str,
) -> AgentEdit {
    agent_client_remove_mcp_path(id, config_path.as_ref(), binary_path)
}

pub fn agent_client_remove_mcp_path(
    id: AgentClientId,
    config_path: &OsStr,
    binary_path: &str,
) -> AgentEdit {
    super::registry_edit::edit(id, config_path, binary_path, true)
}

fn normalize_absolute(
    input: &[u8],
    windows: bool,
) -> Result<Vec<u8>, ResolveError> {
    let mut input = input.to_vec();
    if windows {
        for byte in &mut input {
            if *byte == b'\\' {
                *byte = b'/';
            }
        }
    }
    let (mut prefix, rest, unc) = if windows {
        if input.first().is_some_and(u8::is_ascii_alphabetic)
            && input.get(1..3) == Some(b":/")
        {
            (input[..3].to_ascii_uppercase(), &input[3..], false)
        } else if let Some(rest) = input.strip_prefix(b"//") {
            (b"//".to_vec(), rest, true)
        } else {
            return Err(ResolveError);
        }
    } else {
        (
            b"/".to_vec(),
            input.strip_prefix(b"/").ok_or(ResolveError)?,
            false,
        )
    };
    let mut parts = Vec::new();
    for component in rest
        .split(|&byte| byte == b'/')
        .filter(|part| !part.is_empty() && *part != b".")
    {
        if component == b".."
            || (windows
                && (matches!(component.last(), Some(b'.' | b' '))
                    || component.contains(&b':')))
        {
            return Err(ResolveError);
        }
        parts.push(component);
    }
    if unc && parts.len() < 2 {
        return Err(ResolveError);
    }
    prefix.extend_from_slice(&parts.join(&b'/'));
    Ok(prefix)
}

pub(super) fn trim_scalar(value: &str) -> &str {
    let value = value.trim_matches(|c: char| c.is_ascii_whitespace());
    if value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')))
    {
        &value[1..value.len() - 1]
    } else {
        value
    }
}

fn rovo_override(
    config: &OsStr,
    options: &ResolveOptions<'_>,
) -> Result<Option<OsString>, ResolveError> {
    use std::io::Read;
    let Ok(file) = std::fs::File::open(config) else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(8 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ResolveError)?;
    if bytes.len() > 8 * 1024 * 1024 {
        return Err(ResolveError);
    }
    let mut in_mcp = false;
    let mut found = None;
    let text = bytes.split(|&byte| byte == 0).next().unwrap_or_default();
    for line in text.split(|&byte| byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let indent = line.iter().take_while(|&&byte| byte == b' ').count();
        let body = &line[indent..];
        if body.starts_with(b"\t") {
            return Err(ResolveError);
        }
        if line == b"mcp:" {
            in_mcp = true;
        } else if indent == 0 && !line.is_empty() && !line.starts_with(b"#") {
            in_mcp = false;
        } else if in_mcp
            && indent > 0
            && let Some(value) = body.strip_prefix(b"mcpConfigPath:")
        {
            if found.is_some()
                || value.is_empty()
                || matches!(value.first(), Some(b'|' | b'>'))
            {
                return Err(ResolveError);
            }
            let value = value.trim_ascii();
            let value = match value {
                [b'"', body @ .., b'"'] | [b'\'', body @ .., b'\''] => body,
                _ => value,
            };
            if value.is_empty() {
                return Err(ResolveError);
            }
            found = Some(value);
        }
    }
    let Some(value) = found else {
        return Ok(None);
    };
    let expanded = if let Some(rest) = value.strip_prefix(b"~/").or_else(|| {
        options
            .is_windows
            .then(|| value.strip_prefix(b"~\\"))
            .flatten()
    }) {
        [options.home_dir.as_bytes(), b"/", rest].concat()
    } else {
        value.to_owned()
    };
    let root = normalize_absolute(
        options.home(".rovodev").as_encoded_bytes(),
        options.is_windows,
    )?;
    let target = normalize_absolute(&expanded, options.is_windows)?;
    let prefix_matches = target.get(..root.len()).is_some_and(|prefix| {
        if options.is_windows {
            prefix.eq_ignore_ascii_case(&root)
        } else {
            prefix == root
        }
    });
    if !prefix_matches
        || target.get(root.len()) != Some(&b'/')
        || target.len() <= root.len() + 1
    {
        return Err(ResolveError);
    }
    super::detection::os_path(target)
        .map(std::path::PathBuf::into_os_string)
        .map(Some)
        .ok_or(ResolveError)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_clients_registry_is_stable_and_callback_driven() {
        assert_eq!(agent_client_count(), 20);
        let names = [
            "qoder",
            "kimi",
            "gitlab-duo",
            "rovo-dev",
            "amp",
            "devin",
            "tabnine",
            "continue",
            "visual-studio",
            "trae",
            "roo-code",
            "amazon-q",
            "codebuddy",
            "ibm-bob-ide",
            "ibm-bob-shell",
            "pochi",
            "pi",
            "sourcegraph-cody",
            "omp",
            "agentty",
        ];
        let capabilities = [
            CAP_MCP | CAP_SKILL | CAP_AGENT | CAP_HOOK,
            CAP_MCP | CAP_INSTRUCTIONS | CAP_SKILL | CAP_HOOK,
            CAP_MCP | CAP_HOOK,
            CAP_MCP | CAP_INSTRUCTIONS | CAP_SKILL | CAP_AGENT,
            CAP_MCP | CAP_INSTRUCTIONS | CAP_SKILL,
            CAP_MCP | CAP_INSTRUCTIONS | CAP_SKILL | CAP_HOOK,
            CAP_MCP,
            CAP_MCP,
            CAP_MCP,
            CAP_MCP,
            CAP_MCP,
            CAP_MCP,
            CAP_MCP | CAP_INSTRUCTIONS | CAP_SKILL | CAP_AGENT,
            CAP_MCP | CAP_INSTRUCTIONS | CAP_SKILL,
            CAP_MCP | CAP_INSTRUCTIONS,
            CAP_MCP | CAP_INSTRUCTIONS | CAP_SKILL | CAP_AGENT,
            CAP_INSTRUCTIONS | CAP_SKILL,
            CAP_MCP,
            CAP_MCP | CAP_SKILL | CAP_AGENT,
            CAP_MCP | CAP_SKILL,
        ];
        for index in 0..agent_client_count() {
            let profile = agent_client_at(index).unwrap();
            assert_eq!(profile.id as usize, index);
            assert_eq!(profile.stable_id, names[index]);
            assert_eq!(profile.capabilities, capabilities[index]);
            assert!(!profile.display_name.is_empty());
            assert_eq!(
                agent_client_by_stable_id(profile.stable_id).unwrap().id,
                profile.id
            );
            assert_eq!(
                agent_client_by_id(profile.id).stable_id,
                profile.stable_id
            );
            assert_eq!(
                profile.install_mcp.is_some(),
                profile.id != AgentClientId::Pi
            );
            assert_eq!(
                profile.remove_mcp.is_some(),
                profile.id != AgentClientId::Pi
            );
        }
        assert!(agent_client_at(20).is_none());
        assert!(agent_client_by_stable_id("unknown").is_none());
    }

    #[test]
    fn agent_clients_visual_studio_cleanup_survives_missing_command() {
        let options = ResolveOptions {
            home_dir: "C:/Users/test",
            is_windows: true,
            path_exists: Some(&|path| path == "C:/Users/test/.mcp.json"),
            command_exists: Some(&|_| false),
            ..Default::default()
        };
        assert!(!agent_client_detect(AgentClientId::VisualStudio, &options));
        assert!(agent_client_cleanup_candidate(
            AgentClientId::VisualStudio,
            &options
        ));
    }

    #[test]
    fn agent_clients_roo_code_requires_an_explicit_existing_config() {
        let mut options = ResolveOptions {
            home_dir: "/home/test",
            path_exists: Some(&|path| path == "/home/test/roo.json"),
            ..Default::default()
        };
        assert_eq!(
            agent_client_resolve_path(AgentClientId::RooCode, &options),
            Ok(None)
        );
        options.roo_config_path = Some("/home/test/roo.json".as_ref());
        assert_eq!(
            agent_client_resolve_path(AgentClientId::RooCode, &options),
            Ok(Some("/home/test/roo.json".into()))
        );
        assert!(agent_client_detect(AgentClientId::RooCode, &options));
    }
}

#[cfg(test)]
#[path = "registry_test.rs"]
mod fixture_tests;
