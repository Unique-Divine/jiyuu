//! The agent client registry: clients installed from their registry profile
//! (MCP entry by profile, then each client's durable context).

use crate::install::engine::append_path;
use std::ffi::{OsStr, OsString};

use super::{
    BUF_1K, Engine, ProfileSet, env, file_exists, fit, prepare_config_parent,
    say,
};
use crate::client_config::{
    AgentEdit, LegacyVerifyAgent, current_platform_is_windows,
    legacy_verify_agent_content, optional_hook_supported,
};
use crate::clients::{
    AgentClientId, AgentClientProfile, CAP_MCP, GraphDialect, ResolveOptions,
    agent_cli_exists, agent_client_at, agent_client_count, agent_client_detect,
    agent_client_resolve_path_native, expand_user_path_native,
};
use crate::hooks;

/// `cbm_safe_getenv`: a variable's value when set and shorter than the size.
type EnvLookup<'a> = &'a dyn Fn(&str, usize) -> Option<OsString>;

/// `cbm_agent_registry_context_t`: the directories and probes the registry
/// resolves client paths against.
pub(in crate::install) struct RegistryContext {
    home: std::path::PathBuf,
    xdg_config_home: Option<OsString>,
    appdata_dir: Option<OsString>,
    glab_config_dir: Option<OsString>,
    kimi_code_home: Option<OsString>,
    continue_config_path: Option<OsString>,
    trae_config_path: Option<OsString>,
    roo_config_path: Option<OsString>,
    cody_config_path: Option<OsString>,
    omp_agent_dir: Option<OsString>,
    agentty_mcp_config: Option<OsString>,
    is_windows: bool,
    command_exists: Box<dyn Fn(&str) -> bool>,
}

/// `cbm_omp_agent_dir`.
fn omp_agent_dir(
    home: &std::path::Path,
    lookup: EnvLookup<'_>,
) -> Option<OsString> {
    if let Some(profile) =
        lookup("OMP_PROFILE", 256).filter(|profile| !profile.is_empty())
    {
        if !profile.as_encoded_bytes().iter().copied().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
        }) {
            return None;
        }
        // The check above leaves only ASCII, so this is the whole name.
        let profile = profile.to_str()?;
        return fit(
            append_path(home, &format!(".omp/profiles/{profile}/agent")),
            BUF_1K,
        )
        .map(Into::into);
    }
    if let Some(agent_dir) =
        lookup("PI_CODING_AGENT_DIR", BUF_1K).filter(|dir| !dir.is_empty())
    {
        return expand_user_path_native(home, &agent_dir);
    }
    fit(append_path(home, ".omp/agent"), BUF_1K).map(Into::into)
}

/// `cbm_agent_registry_env_path`.
fn env_path(
    env_name: &str,
    home: &std::path::Path,
    lookup: EnvLookup<'_>,
) -> Option<OsString> {
    lookup(env_name, BUF_1K)
        .filter(|configured| !configured.is_empty())
        .and_then(|configured| expand_user_path_native(home, &configured))
}

/// `cbm_agent_registry_path_exists`: a symlink does not count as present.
fn registry_path_exists(path: &OsStr) -> bool {
    if path.is_empty() {
        return false;
    }
    #[cfg(not(windows))]
    {
        std::fs::symlink_metadata(path)
            .is_ok_and(|state| !state.file_type().is_symlink())
    }
    #[cfg(windows)]
    {
        std::fs::metadata(path).is_ok()
    }
}

impl RegistryContext {
    /// `cbm_init_agent_registry_context`.
    pub(in crate::install) fn init(home: &std::path::Path) -> Self {
        let probe_home = home.to_owned();
        // `cbm_agent_registry_command_exists`.
        Self::resolve(
            home,
            &env,
            Box::new(move |command| agent_cli_exists(command, &probe_home)),
        )
    }

    fn resolve(
        home: &std::path::Path,
        lookup: EnvLookup<'_>,
        command_exists: Box<dyn Fn(&str) -> bool>,
    ) -> Self {
        Self {
            home: home.to_owned(),
            xdg_config_home: env_path("XDG_CONFIG_HOME", home, lookup),
            appdata_dir: env_path("APPDATA", home, lookup),
            glab_config_dir: env_path("GLAB_CONFIG_DIR", home, lookup),
            kimi_code_home: env_path("KIMI_CODE_HOME", home, lookup),
            continue_config_path: env_path(
                "CBM_CONTINUE_CONFIG_PATH",
                home,
                lookup,
            ),
            trae_config_path: env_path("CBM_TRAE_CONFIG_PATH", home, lookup),
            roo_config_path: env_path("CBM_ROO_CONFIG_PATH", home, lookup),
            cody_config_path: env_path("CBM_CODY_CONFIG_PATH", home, lookup),
            omp_agent_dir: omp_agent_dir(home, lookup),
            agentty_mcp_config: env_path("AGENTTY_MCP_CONFIG", home, lookup),
            is_windows: cfg!(windows),
            command_exists,
        }
    }

    pub(in crate::install) fn options(&self) -> ResolveOptions<'_> {
        ResolveOptions {
            home_dir: self.home.as_os_str(),
            xdg_config_home: self.xdg_config_home.as_deref(),
            appdata_dir: self.appdata_dir.as_deref(),
            glab_config_dir: self.glab_config_dir.as_deref(),
            kimi_code_home: self.kimi_code_home.as_deref(),
            continue_config_path: self.continue_config_path.as_deref(),
            trae_config_path: self.trae_config_path.as_deref(),
            roo_config_path: self.roo_config_path.as_deref(),
            cody_config_path: self.cody_config_path.as_deref(),
            omp_agent_dir: self.omp_agent_dir.as_deref(),
            agentty_mcp_config: self.agentty_mcp_config.as_deref(),
            is_windows: self.is_windows,
            path_exists: Some(&registry_path_exists),
            command_exists: Some(&*self.command_exists),
        }
    }

    /// The Windows application data directory, when it applies.
    fn windows_appdata(&self) -> Option<&std::path::Path> {
        self.appdata_dir
            .as_deref()
            .filter(|dir| self.is_windows && !dir.is_empty())
            .map(std::path::Path::new)
    }

    /// `cbm_gitlab_hooks_path`.
    fn gitlab_hooks_path(&self) -> Option<std::path::PathBuf> {
        let (base, suffix) = match self.windows_appdata() {
            Some(appdata) => (appdata, "GitLab/duo/hooks.json"),
            None => (self.home.as_path(), ".gitlab/duo/hooks.json"),
        };
        fit(append_path(base, suffix), BUF_1K)
    }

    /// `cbm_devin_user_dir`.
    fn devin_user_dir(&self) -> Option<std::path::PathBuf> {
        let (base, suffix) = match self.windows_appdata() {
            Some(appdata) => (appdata, "devin"),
            None => (self.home.as_path(), ".config/devin"),
        };
        fit(append_path(base, suffix), BUF_1K)
    }

    /// The Kimi home both Kimi blocks start from.
    fn kimi_home(&self) -> OsString {
        match self.kimi_code_home.as_deref() {
            Some(kimi_home) if !kimi_home.is_empty() => kimi_home.to_owned(),
            _ => append_path(&self.home, ".kimi-code").into(),
        }
    }

    /// The Oh My Pi agent directory both omp blocks start from.
    fn omp_dir(&self) -> Option<OsString> {
        match self.omp_agent_dir.as_deref() {
            Some(agent_dir) if !agent_dir.is_empty() => {
                Some(agent_dir.to_owned())
            }
            _ => fit(append_path(&self.home, ".omp/agent"), BUF_1K)
                .map(Into::into),
        }
    }
}

/// `cbm_client_adapter_pi` over the MCP tool registry of the linked C.
#[cfg(feature = "native-engine-abi")]
fn pi_adapter(binary_path: &str) -> Option<String> {
    use std::ffi::{CStr, c_char, c_int};
    unsafe extern "C" {
        fn cbm_mcp_tool_count() -> c_int;
        fn cbm_mcp_tool_name(index: c_int) -> *const c_char;
    }
    // SAFETY: the count getter takes no arguments.
    let count = unsafe { cbm_mcp_tool_count() };
    let mut names = Vec::new();
    for index in 0..count {
        // SAFETY: the getter returns NULL or a static NUL-terminated name.
        let name = unsafe {
            let name = cbm_mcp_tool_name(index);
            if name.is_null() {
                continue;
            }
            CStr::from_ptr(name)
        };
        if let Ok(name) = name.to_str() {
            names.push(name);
        }
    }
    crate::clients::client_adapter_pi(binary_path, &names)
}

// shortcut: pure-Rust tests link no C, so there is no tool registry to read.
#[cfg(not(feature = "native-engine-abi"))]
fn pi_adapter(_binary_path: &str) -> Option<String> {
    None
}

fn profile_set<'a>(
    label: &'a str,
    verify_path: &'a (impl AsRef<OsStr> + ?Sized),
    binary_path: Option<&'a str>,
    legacy: LegacyVerifyAgent,
    dialect: GraphDialect,
) -> ProfileSet<'a> {
    profile_set_path(label, verify_path.as_ref(), binary_path, legacy, dialect)
}

fn profile_set_path<'a>(
    label: &'a str,
    verify_path: &'a OsStr,
    binary_path: Option<&'a str>,
    legacy: LegacyVerifyAgent,
    dialect: GraphDialect,
) -> ProfileSet<'a> {
    ProfileSet {
        label,
        verify_path,
        binary_path,
        legacy_verify_content: Some(legacy_verify_agent_content(legacy)),
        dialect,
        force_handoff: false,
    }
}

/// `cbm_agent_client_resolve_path` into the C's 1 KiB buffer: the path when
/// the client has one that fits.
fn resolve_path(
    profile: &AgentClientProfile,
    options: &ResolveOptions<'_>,
) -> Option<OsString> {
    agent_client_resolve_path_native(profile.id, options)
        .ok()
        .flatten()
        .filter(|path| path.len() < BUF_1K)
}

impl Engine<'_> {
    /// `print_detected_registry_agents`.
    pub(in crate::install) fn print_detected_registry_agents(
        &mut self,
        home: &std::path::Path,
        any: &mut bool,
    ) {
        let registry = RegistryContext::init(home);
        self.print_detected_registry(&registry, any);
    }

    fn print_detected_registry(
        &mut self,
        registry: &RegistryContext,
        any: &mut bool,
    ) {
        let options = registry.options();
        for profile in (0..agent_client_count()).filter_map(agent_client_at) {
            if (self.selection.is_none()
                || self.selects_registry_client(profile.id))
                && agent_client_detect(profile.id, &options)
            {
                let _ = write!(self.out, " {}", profile.display_name);
                *any = true;
            }
        }
    }

    /// `install_qoder_durable_context`.
    fn install_qoder_durable_context(
        &mut self,
        home: &std::path::Path,
        binary_path: &str,
        settings_path: &std::path::Path,
        config_resolved: bool,
        force: bool,
        dry_run: bool,
    ) {
        let skills_dir = append_path(home, ".qoder/skills");
        let agent_path = append_path(home, ".qoder/agents/codebase-memory.md");
        self.install_agent_skill("Qoder CLI", &skills_dir, force, dry_run);
        self.install_tiered_agent_profiles(
            profile_set(
                "Qoder CLI",
                &agent_path,
                Some(binary_path),
                LegacyVerifyAgent::Qoder,
                GraphDialect::Qoder,
            ),
            dry_run,
        );
        let hook_supported = optional_hook_supported(
            Some("qoder"),
            current_platform_is_windows(),
        );
        if self.planning() {
            if hook_supported {
                self.plan_record("Qoder CLI", "hook", settings_path);
            }
            return;
        }
        if !self.hooks {
            if !dry_run
                && config_resolved
                && file_exists(settings_path)
                && hooks::remove_qoder_context_hook(settings_path, binary_path)
                    .is_err()
            {
                self.record_error(
                    false,
                    "Qoder CLI",
                    "hook_disable",
                    settings_path,
                );
            }
            self.print_hooks_skipped();
            return;
        }
        if !hook_supported {
            say!(
                self,
                "  hooks: withheld because no documented executor is available"
            );
            return;
        }
        if !config_resolved {
            say!(
                self,
                "  hook: skipped because the settings path was unresolved"
            );
            return;
        }
        let mut installed = true;
        if !dry_run
            && (!prepare_config_parent(settings_path)
                || hooks::upsert_qoder_context_hook(settings_path, binary_path)
                    .is_err())
        {
            installed = false;
            self.record_error(
                false,
                "Qoder CLI",
                "context_hook_install",
                settings_path,
            );
        }
        if installed {
            say!(
                self,
                "  hooks: {settings_path} (SessionStart + SubagentStart + PostToolUse Read)",
                settings_path = super::shown(settings_path)
            );
        }
    }

    /// `install_gitlab_durable_context`.
    fn install_gitlab_durable_context(
        &mut self,
        registry: &RegistryContext,
        binary_path: &str,
        dry_run: bool,
    ) {
        let Some(hooks_path) = registry.gitlab_hooks_path() else {
            self.record_error(
                false,
                "GitLab Duo CLI",
                "hook_resolve",
                "hooks.json",
            );
            return;
        };
        let hook_supported =
            optional_hook_supported(Some("gitlab"), registry.is_windows);
        if self.planning() {
            if hook_supported {
                self.plan_record("GitLab Duo CLI", "hook", &hooks_path);
            }
            return;
        }
        if !self.hooks {
            if !dry_run
                && file_exists(&hooks_path)
                && hooks::remove_gitlab_session_hook(&hooks_path, binary_path)
                    .is_err()
            {
                self.record_error(
                    false,
                    "GitLab Duo CLI",
                    "hook_disable",
                    &hooks_path,
                );
            }
            self.print_hooks_skipped();
            return;
        }
        if !hook_supported {
            say!(
                self,
                "  hook: withheld on Windows (vendor hook shell is undocumented)"
            );
            return;
        }
        let mut installed = true;
        if !dry_run
            && (!prepare_config_parent(&hooks_path)
                || hooks::upsert_gitlab_session_hook(&hooks_path, binary_path)
                    .is_err())
        {
            installed = false;
            self.record_error(
                false,
                "GitLab Duo CLI",
                "session_hook_install",
                &hooks_path,
            );
        }
        if installed {
            say!(
                self,
                "  hook: {hooks_path} (SessionStart; experimental vendor surface)",
                hooks_path = crate::install::engine::shown(&hooks_path)
            );
        }
    }

    /// `install_devin_durable_context`.
    #[allow(clippy::too_many_arguments)]
    fn install_devin_durable_context(
        &mut self,
        registry: &RegistryContext,
        binary_path: &str,
        config_path: &std::path::Path,
        config_resolved: bool,
        inherit_claude_session: bool,
        force: bool,
        dry_run: bool,
    ) {
        let Some(devin_dir) = registry.devin_user_dir() else {
            self.record_error(
                false,
                "Devin CLI / Local",
                "context_resolve",
                "devin",
            );
            return;
        };
        let instructions_path = append_path(&devin_dir, "AGENTS.md");
        let skills_dir = append_path(&devin_dir, "skills");
        self.install_managed_agent_instructions(
            "Devin CLI / Local",
            &instructions_path,
            dry_run,
        );
        self.install_agent_skill(
            "Devin CLI / Local",
            &skills_dir,
            force,
            dry_run,
        );
        let hook_supported =
            optional_hook_supported(Some("devin"), registry.is_windows);
        if self.planning() {
            if hook_supported {
                self.plan_record("Devin CLI / Local", "hook", config_path);
            }
            return;
        }
        if !self.hooks {
            if !dry_run
                && config_resolved
                && file_exists(config_path)
                && hooks::remove_devin_context_hooks(config_path, binary_path)
                    .is_err()
            {
                self.record_error(
                    false,
                    "Devin CLI / Local",
                    "hook_disable",
                    config_path,
                );
            }
            self.print_hooks_skipped();
            return;
        }
        if !hook_supported {
            say!(
                self,
                "  hooks: withheld on Windows (vendor hook shell is undocumented)"
            );
            return;
        }
        if !config_resolved {
            say!(
                self,
                "  hooks: skipped because the config path was unresolved"
            );
            return;
        }
        let mut installed = true;
        if !dry_run
            && ((inherit_claude_session
                && hooks::remove_devin_session_hook(config_path, binary_path)
                    .is_err())
                || hooks::upsert_devin_context_hooks(
                    config_path,
                    binary_path,
                    !inherit_claude_session,
                )
                .is_err())
        {
            installed = false;
            self.record_error(
                false,
                "Devin CLI / Local",
                "lifecycle_hook_install",
                config_path,
            );
        }
        if installed {
            say!(
                self,
                "  hooks: {}UserPromptSubmit + PostCompaction (fail-open context)",
                if inherit_claude_session {
                    ""
                } else {
                    "SessionStart + "
                }
            );
        }
    }

    /// `install_pi_durable_context`.
    fn install_pi_durable_context(
        &mut self,
        home: &std::path::Path,
        binary_path: &str,
        force: bool,
        dry_run: bool,
    ) {
        let instructions_path = append_path(home, ".pi/agent/AGENTS.md");
        let skills_dir = append_path(home, ".pi/agent/skills");
        let extension_path = append_path(home, ".pi/agent/extensions/cbmem.ts");
        self.install_managed_agent_instructions(
            "Pi",
            &instructions_path,
            dry_run,
        );
        self.install_agent_skill("Pi", &skills_dir, force, dry_run);
        // Pi has no MCP client, so this bridge is its only route to the graph.
        self.install_generated_client_extension(
            "Pi",
            &extension_path,
            binary_path,
            pi_adapter,
            dry_run,
        );
    }

    /// `install_kimi_durable_context`.
    fn install_kimi_durable_context(
        &mut self,
        registry: &RegistryContext,
        binary_path: &str,
        force: bool,
        dry_run: bool,
    ) {
        let kimi_home = std::path::PathBuf::from(registry.kimi_home());
        let instructions_path = super::append_path(&kimi_home, "AGENTS.md");
        let skills_dir = super::append_path(&kimi_home, "skills");
        let config_path = super::append_path(&kimi_home, "config.toml");
        self.install_managed_agent_instructions_path(
            "Kimi Code CLI",
            &instructions_path,
            dry_run,
        );
        self.install_agent_skill_path(
            "Kimi Code CLI",
            &skills_dir,
            force,
            dry_run,
        );
        if self.planning() {
            self.plan_record("Kimi Code CLI", "hook", &config_path);
            return;
        }
        if !self.hooks {
            if !dry_run
                && std::fs::metadata(&config_path).is_ok()
                && hooks::remove_kimi_context_hook_path(&config_path).is_err()
            {
                self.record_error(
                    false,
                    "Kimi Code CLI",
                    "hook_disable",
                    &config_path,
                );
            }
            self.print_hooks_skipped();
            return;
        }
        let mut installed = true;
        if !dry_run
            && (!super::prepare_config_parent_os(config_path.as_os_str())
                || hooks::upsert_kimi_context_hook_path(
                    &config_path,
                    binary_path,
                )
                .is_err())
        {
            installed = false;
            self.record_error(
                false,
                "Kimi Code CLI",
                "prompt_hook_install",
                &config_path,
            );
        }
        if installed {
            say!(
                self,
                "  hook: {} (UserPromptSubmit)",
                crate::install::engine::shown(&config_path)
            );
        }
    }

    /// `install_rovo_durable_context`.
    fn install_rovo_durable_context(
        &mut self,
        home: &std::path::Path,
        force: bool,
        dry_run: bool,
    ) {
        let instructions_path = append_path(home, ".rovodev/AGENTS.md");
        let skills_dir = append_path(home, ".rovodev/skills");
        let agent_path =
            append_path(home, ".rovodev/subagents/codebase-memory.md");
        self.install_managed_agent_instructions(
            "Rovo Dev CLI",
            &instructions_path,
            dry_run,
        );
        self.install_agent_skill("Rovo Dev CLI", &skills_dir, force, dry_run);
        self.install_tiered_agent_profiles(
            profile_set(
                "Rovo Dev CLI",
                &agent_path,
                None,
                LegacyVerifyAgent::Rovo,
                GraphDialect::Rovo,
            ),
            dry_run,
        );
    }

    /// `install_amp_durable_context`.
    fn install_amp_durable_context(
        &mut self,
        home: &std::path::Path,
        force: bool,
        dry_run: bool,
    ) {
        let instructions_path = append_path(home, ".config/amp/AGENTS.md");
        let skills_dir = append_path(home, ".config/agents/skills");
        self.install_managed_agent_instructions(
            "Amp",
            &instructions_path,
            dry_run,
        );
        self.install_agent_skill("Amp", &skills_dir, force, dry_run);
    }

    /// `install_codebuddy_durable_context`.
    fn install_codebuddy_durable_context(
        &mut self,
        home: &std::path::Path,
        force: bool,
        dry_run: bool,
    ) {
        let instructions_path = append_path(home, ".codebuddy/CODEBUDDY.md");
        let skills_dir = append_path(home, ".codebuddy/skills");
        let agent_path =
            append_path(home, ".codebuddy/agents/codebase-memory.md");
        self.install_managed_agent_instructions(
            "CodeBuddy Code CLI",
            &instructions_path,
            dry_run,
        );
        self.install_agent_skill(
            "CodeBuddy Code CLI",
            &skills_dir,
            force,
            dry_run,
        );
        self.install_tiered_agent_profiles(
            profile_set(
                "CodeBuddy Code CLI",
                &agent_path,
                None,
                LegacyVerifyAgent::CodeBuddy,
                GraphDialect::Codebuddy,
            ),
            dry_run,
        );
    }

    /// `install_bob_durable_context`.
    fn install_bob_durable_context(
        &mut self,
        home: &std::path::Path,
        ide: bool,
        force: bool,
        dry_run: bool,
    ) {
        let rules_path = append_path(home, ".bob/rules/codebase-memory.md");
        self.install_managed_agent_instructions(
            if ide { "IBM Bob IDE" } else { "IBM Bob Shell" },
            &rules_path,
            dry_run,
        );
        if ide {
            let skills_dir = append_path(home, ".bob/skills");
            self.install_agent_skill("IBM Bob IDE", &skills_dir, force, dry_run);
        }
    }

    /// `install_pochi_durable_context`.
    fn install_pochi_durable_context(
        &mut self,
        home: &std::path::Path,
        force: bool,
        dry_run: bool,
    ) {
        let instructions_path = append_path(home, ".pochi/README.pochi.md");
        let skills_dir = append_path(home, ".pochi/skills");
        let agent_path = append_path(home, ".pochi/agents/codebase-memory.md");
        self.install_managed_agent_instructions(
            "Pochi",
            &instructions_path,
            dry_run,
        );
        self.install_agent_skill("Pochi", &skills_dir, force, dry_run);
        self.install_tiered_agent_profiles(
            profile_set(
                "Pochi",
                &agent_path,
                None,
                LegacyVerifyAgent::Pochi,
                GraphDialect::Pochi,
            ),
            dry_run,
        );
    }

    /// `install_omp_durable_context`.
    fn install_omp_durable_context(
        &mut self,
        registry: &RegistryContext,
        force: bool,
        dry_run: bool,
    ) {
        let Some(agent_dir) = registry.omp_dir().map(std::path::PathBuf::from)
        else {
            self.record_error(false, "Oh My Pi (omp)", "context_resolve", "omp");
            return;
        };
        let skills_dir = super::append_path(&agent_dir, "skills");
        let agent_path =
            super::append_path(&agent_dir, "agents/codebase-memory.md");
        self.install_agent_skill_path(
            "Oh My Pi (omp)",
            &skills_dir,
            force,
            dry_run,
        );
        self.install_tiered_agent_profiles(
            profile_set_path(
                "Oh My Pi (omp)",
                agent_path.as_os_str(),
                None,
                LegacyVerifyAgent::Omp,
                GraphDialect::Omp,
            ),
            dry_run,
        );
    }

    /// `install_agent_client_registry`.
    pub(in crate::install) fn install_agent_client_registry(
        &mut self,
        home: &std::path::Path,
        binary_path: &str,
        inherit_claude_session: bool,
        force: bool,
        dry_run: bool,
    ) {
        let registry = RegistryContext::init(home);
        self.install_registry_clients(
            &registry,
            binary_path,
            inherit_claude_session,
            force,
            dry_run,
        );
    }

    fn install_registry_clients(
        &mut self,
        registry: &RegistryContext,
        binary_path: &str,
        inherit_claude_session: bool,
        force: bool,
        dry_run: bool,
    ) {
        let home = registry.home.as_path();
        let options = registry.options();
        for profile in (0..agent_client_count()).filter_map(agent_client_at) {
            if (self.selection.is_some()
                && !self.selects_registry_client(profile.id))
                || !agent_client_detect(profile.id, &options)
            {
                continue;
            }
            if !self.planning() {
                say!(self, "{}:", profile.display_name);
            }

            let mut config_path = std::path::PathBuf::new();
            let mut config_resolved = false;
            if profile.capabilities & CAP_MCP != 0 {
                match (resolve_path(profile, &options), profile.install_mcp) {
                    (Some(path), Some(install_mcp)) => {
                        config_resolved = true;
                        let display = crate::install::engine::shown(&path);
                        if self.planning() {
                            self.plan_record(
                                profile.display_name,
                                "mcp_config",
                                &path,
                            );
                        } else {
                            let edit_result = if dry_run {
                                AgentEdit::Ok
                            } else if super::prepare_config_parent_os(&path) {
                                install_mcp(profile.id, &path, binary_path)
                            } else {
                                AgentEdit::Error
                            };
                            if edit_result == AgentEdit::Foreign {
                                self.record_error(
                                    false,
                                    profile.display_name,
                                    "mcp_foreign",
                                    &path,
                                );
                            } else if edit_result != AgentEdit::Ok {
                                self.record_error(
                                    false,
                                    profile.display_name,
                                    "mcp_install",
                                    &path,
                                );
                            } else {
                                say!(self, "  mcp: {display}");
                            }
                        }
                        config_path = path.into();
                    }
                    _ => self.record_error(
                        false,
                        profile.display_name,
                        "mcp_resolve",
                        profile.stable_id,
                    ),
                }
            }

            match profile.id {
                AgentClientId::Qoder => self.install_qoder_durable_context(
                    home,
                    binary_path,
                    &config_path,
                    config_resolved,
                    force,
                    dry_run,
                ),
                AgentClientId::Kimi => self.install_kimi_durable_context(
                    registry,
                    binary_path,
                    force,
                    dry_run,
                ),
                AgentClientId::GitlabDuo => self.install_gitlab_durable_context(
                    registry,
                    binary_path,
                    dry_run,
                ),
                AgentClientId::RovoDev => {
                    self.install_rovo_durable_context(home, force, dry_run)
                }
                AgentClientId::Amp => {
                    self.install_amp_durable_context(home, force, dry_run)
                }
                AgentClientId::Devin => self.install_devin_durable_context(
                    registry,
                    binary_path,
                    &config_path,
                    config_resolved,
                    inherit_claude_session,
                    force,
                    dry_run,
                ),
                AgentClientId::Codebuddy => {
                    self.install_codebuddy_durable_context(home, force, dry_run)
                }
                AgentClientId::IbmBobIde => {
                    self.install_bob_durable_context(home, true, force, dry_run)
                }
                AgentClientId::IbmBobShell => {
                    self.install_bob_durable_context(home, false, force, dry_run)
                }
                AgentClientId::Pochi => {
                    self.install_pochi_durable_context(home, force, dry_run)
                }
                AgentClientId::Pi => self.install_pi_durable_context(
                    home,
                    binary_path,
                    force,
                    dry_run,
                ),
                AgentClientId::Omp => {
                    self.install_omp_durable_context(registry, force, dry_run)
                }
                AgentClientId::Agentty => {
                    let skills_dir = append_path(home, ".agentty/skills");
                    self.install_agent_skill(
                        profile.display_name,
                        &skills_dir,
                        force,
                        dry_run,
                    );
                }
                _ => {}
            }
        }
    }
}

#[path = "registry_uninstall.rs"]
mod uninstall;

#[cfg(test)]
#[path = "registry_test.rs"]
mod tests;
