//! The Scout, Verify and Audit documents of one client, on the engine's
//! plan, error and output state. Same steps as `cbm_rust_tiered_profiles`,
//! which the C installer still calls until the entry switches to Rust.

use super::{Engine, prepare_config_parent_os, say};
use super::{
    text_migrate_owned_document_path, text_remove_owned_document_any_path,
};
use crate::clients::{
    GraphAccess, GraphDialect, GraphTier, graph_dialect_direct_capable,
    graph_tier_slug, render_graph_profile, render_graph_profile_codex_rc1,
    render_graph_profile_legacy, render_graph_profile_opencode_v0108,
    render_graph_prompt, render_graph_prompt_legacy,
};
use crate::tiered_profiles::{PATH_CAPACITY, sibling_path};

/// `cbm_tiered_profile_set_t`.
#[derive(Clone, Copy)]
pub(in crate::install) struct ProfileSet<'a> {
    pub label: &'a str,
    pub verify_path: &'a std::ffi::OsStr,
    pub binary_path: Option<&'a str>,
    pub legacy_verify_content: Option<&'a str>,
    pub dialect: GraphDialect,
    pub force_handoff: bool,
}

/// `tiered_profile_action_t`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::install) enum TieredAction {
    Plan,
    PreviewInstall,
    Install,
    PreviewUninstall,
    Uninstall,
}

const TIERS: [GraphTier; 3] =
    [GraphTier::Scout, GraphTier::Verify, GraphTier::Audit];

fn render(
    profiles: &ProfileSet<'_>,
    prompts: bool,
    tier: GraphTier,
    access: GraphAccess,
) -> Option<String> {
    if prompts {
        Some(render_graph_prompt(tier, access))
    } else {
        render_graph_profile(
            profiles.dialect,
            tier,
            access,
            profiles.binary_path,
        )
    }
}

/// Earlier renderings that still count as ours for this tier.
fn released(
    profiles: &ProfileSet<'_>,
    prompts: bool,
    tier: GraphTier,
    access: GraphAccess,
) -> Vec<String> {
    if prompts {
        return vec![render_graph_prompt_legacy(tier, access)];
    }
    let alternate = if access == GraphAccess::Direct {
        GraphAccess::Handoff
    } else {
        GraphAccess::Direct
    };
    let (dialect, binary) = (profiles.dialect, profiles.binary_path);
    let mut versions = vec![
        render_graph_profile(dialect, tier, alternate, binary),
        render_graph_profile_legacy(dialect, tier, access, binary),
        render_graph_profile_legacy(dialect, tier, alternate, binary),
    ];
    if dialect == GraphDialect::Codex && access == GraphAccess::Direct {
        versions.push(render_graph_profile_codex_rc1(tier));
    }
    if dialect == GraphDialect::Opencode {
        versions.push(render_graph_profile_opencode_v0108(tier, access));
        versions.push(render_graph_profile_opencode_v0108(tier, alternate));
    }
    versions.into_iter().flatten().collect()
}

impl Engine<'_> {
    /// `tiered_profile_install_action`.
    fn tiered_install_action(&self, dry_run: bool) -> TieredAction {
        if self.planning() {
            TieredAction::Plan
        } else if dry_run {
            TieredAction::PreviewInstall
        } else {
            TieredAction::Install
        }
    }

    /// `install_tiered_agent_profiles`.
    pub(in crate::install) fn install_tiered_agent_profiles(
        &mut self,
        profiles: ProfileSet<'_>,
        dry_run: bool,
    ) {
        let action = self.tiered_install_action(dry_run);
        self.tiered_profiles(&profiles, action, false);
    }

    /// `uninstall_tiered_agent_profiles`.
    pub(in crate::install) fn uninstall_tiered_agent_profiles(
        &mut self,
        profiles: ProfileSet<'_>,
        dry_run: bool,
    ) {
        self.tiered_profiles(&profiles, uninstall_action(dry_run), false);
    }

    /// `install_tiered_profile_prompts`.
    pub(in crate::install) fn install_tiered_profile_prompts(
        &mut self,
        label: &str,
        verify_path: &str,
        dialect: GraphDialect,
        legacy_verify_content: Option<&str>,
        dry_run: bool,
    ) {
        self.install_tiered_profile_prompts_path(
            label,
            std::path::Path::new(verify_path),
            dialect,
            legacy_verify_content,
            dry_run,
        );
    }

    pub(in crate::install) fn install_tiered_profile_prompts_path(
        &mut self,
        label: &str,
        verify_path: &std::path::Path,
        dialect: GraphDialect,
        legacy_verify_content: Option<&str>,
        dry_run: bool,
    ) {
        let action = self.tiered_install_action(dry_run);
        let profiles = prompt_set(
            label,
            verify_path.as_os_str(),
            dialect,
            legacy_verify_content,
        );
        self.tiered_profiles(&profiles, action, true);
    }

    /// `uninstall_tiered_profile_prompts`.
    pub(in crate::install) fn uninstall_tiered_profile_prompts(
        &mut self,
        label: &str,
        verify_path: &str,
        dialect: GraphDialect,
        legacy_verify_content: Option<&str>,
        dry_run: bool,
    ) {
        self.uninstall_tiered_profile_prompts_path(
            label,
            std::path::Path::new(verify_path),
            dialect,
            legacy_verify_content,
            dry_run,
        );
    }

    pub(in crate::install) fn uninstall_tiered_profile_prompts_path(
        &mut self,
        label: &str,
        verify_path: &std::path::Path,
        dialect: GraphDialect,
        legacy_verify_content: Option<&str>,
        dry_run: bool,
    ) {
        let profiles = prompt_set(
            label,
            verify_path.as_os_str(),
            dialect,
            legacy_verify_content,
        );
        self.tiered_profiles(&profiles, uninstall_action(dry_run), true);
    }

    fn tiered_profiles(
        &mut self,
        profiles: &ProfileSet<'_>,
        action: TieredAction,
        prompts: bool,
    ) {
        let kind = if prompts { "prompt" } else { "agent" };
        let label = profiles.label;
        let uninstalling = matches!(
            action,
            TieredAction::PreviewUninstall | TieredAction::Uninstall
        );
        let access = if !profiles.force_handoff
            && graph_dialect_direct_capable(profiles.dialect)
        {
            GraphAccess::Direct
        } else {
            GraphAccess::Handoff
        };
        for tier in TIERS {
            let mut buffer = [0; PATH_CAPACITY];
            let path = sibling_path(
                profiles.verify_path.as_encoded_bytes(),
                graph_tier_slug(tier).as_bytes(),
                &mut buffer,
            )
            .and_then(|path| {
                crate::config_text_edit::config_path(path.to_bytes()).ok()
            });
            let Some(path) = path else {
                self.record_error(
                    uninstalling,
                    label,
                    &format!("{kind}_path"),
                    &profiles.verify_path.to_string_lossy(),
                );
                continue;
            };
            let display = path.to_string_lossy();
            match action {
                TieredAction::Plan => self.plan_record(label, kind, &display),
                TieredAction::PreviewInstall => {
                    say!(self, "  {kind}: {display}")
                }
                // An absent profile gets no line.
                TieredAction::PreviewUninstall => {
                    if std::fs::metadata(path).is_ok() {
                        say!(
                            self,
                            "  {label} {kind}: would remove owned profile {display}"
                        );
                    }
                }
                TieredAction::Install | TieredAction::Uninstall => {
                    let Some(current) = render(profiles, prompts, tier, access)
                    else {
                        self.record_error(
                            uninstalling,
                            label,
                            &format!("{kind}_render"),
                            &display,
                        );
                        continue;
                    };
                    let released = released(profiles, prompts, tier, access);
                    let mut contents: Vec<&str> =
                        released.iter().map(String::as_str).collect();
                    if tier == GraphTier::Verify
                        && let Some(legacy) = profiles.legacy_verify_content
                    {
                        contents.push(legacy);
                    }
                    if uninstalling {
                        let existed = std::fs::metadata(path).is_ok();
                        let result = text_remove_owned_document_any_path(
                            path, &current, &contents,
                        );
                        if result < 0 {
                            self.record_error(
                                true,
                                label,
                                &format!("{kind}_uninstall"),
                                &display,
                            );
                        } else if result > 0 {
                            say!(
                                self,
                                "  {label} {kind}: preserved modified profile {display}"
                            );
                        } else if existed {
                            say!(
                                self,
                                "  {label} {kind}: removed owned profile {display}"
                            );
                        }
                        continue;
                    }
                    let result = if prepare_config_parent_os(path.as_os_str()) {
                        text_migrate_owned_document_path(
                            path, &current, &contents,
                        )
                    } else {
                        -1
                    };
                    if result > 0 {
                        say!(
                            self,
                            "  {kind}: preserved modified profile {display}"
                        );
                    } else if result == 0 {
                        say!(self, "  {kind}: {display}");
                    }
                    if result != 0 {
                        self.record_error(
                            false,
                            label,
                            &format!("{kind}_install"),
                            &display,
                        );
                    }
                }
            }
        }
    }
}

fn uninstall_action(dry_run: bool) -> TieredAction {
    if dry_run {
        TieredAction::PreviewUninstall
    } else {
        TieredAction::Uninstall
    }
}

fn prompt_set<'a>(
    label: &'a str,
    verify_path: &'a std::ffi::OsStr,
    dialect: GraphDialect,
    legacy_verify_content: Option<&'a str>,
) -> ProfileSet<'a> {
    ProfileSet {
        label,
        verify_path,
        binary_path: None,
        legacy_verify_content,
        dialect,
        force_handoff: false,
    }
}

#[cfg(test)]
#[path = "tiered_test.rs"]
mod tests;
