//! The Codex skill: installed under `~/.agents/skills`, migrated there from
//! the older `<codex config>/skills`, and removed from both on uninstall.

use super::{
    BUF_1K, Engine, fit, json_mcp_paths_equal, same_file, say,
    text_migrate_owned_document, text_owned_document_status,
    text_remove_owned_document_any,
};
use crate::client_config;

/// `cbm_codex_skill_state_t`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SkillState {
    Absent,
    Managed,
    Unowned,
    Unsafe,
}

/// `cbm_codex_skill_paths_t`.
#[derive(Debug)]
struct SkillPaths {
    canonical_dir: String,
    legacy_dir: String,
    canonical_file: String,
    legacy_file: String,
    same_dir: bool,
}

/// The C `skill_content`: the one installable skill.
fn skill_content() -> &'static str {
    client_config::SKILLS[0].content
}

/// `cbm_codex_skill_paths_init`.
fn skill_paths_init(home: &str, config_dir: &str) -> Option<SkillPaths> {
    if home.is_empty() || config_dir.is_empty() {
        return None;
    }
    let canonical_dir = fit(format!("{home}/.agents/skills"), BUF_1K)?;
    let legacy_dir = fit(format!("{config_dir}/skills"), BUF_1K)?;
    let canonical_file =
        fit(format!("{canonical_dir}/codebase-memory/SKILL.md"), BUF_1K)?;
    let legacy_file =
        fit(format!("{legacy_dir}/codebase-memory/SKILL.md"), BUF_1K)?;
    let same_dir = json_mcp_paths_equal(&canonical_dir, &legacy_dir)
        || same_file(&canonical_dir, &legacy_dir);
    Some(SkillPaths {
        canonical_dir,
        legacy_dir,
        canonical_file,
        legacy_file,
        same_dir,
    })
}

/// `lstat`, or `stat` on Windows. `Err` carries the state the C returned.
fn inspect(path: &str) -> Result<std::fs::Metadata, SkillState> {
    let result = if cfg!(windows) {
        std::fs::metadata(path)
    } else {
        std::fs::symlink_metadata(path)
    };
    result.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            SkillState::Absent
        } else {
            SkillState::Unsafe
        }
    })
}

/// `cbm_codex_skill_state`.
fn skill_state(skills_dir: &str, skill_file: &str) -> SkillState {
    let Some(skill_dir) = fit(format!("{skills_dir}/codebase-memory"), BUF_1K)
    else {
        return SkillState::Unsafe;
    };
    match inspect(&skill_dir) {
        Err(state) => return state,
        Ok(info) if !info.is_dir() => return SkillState::Unsafe,
        Ok(_) => {}
    }
    match inspect(skill_file) {
        Err(state) => return state,
        Ok(info) if !info.is_file() => return SkillState::Unsafe,
        Ok(_) => {}
    }
    match text_owned_document_status(
        skill_file,
        skill_content(),
        &client_config::RELEASED_SKILL_CONTENTS,
    ) {
        0 => SkillState::Managed,
        1 => SkillState::Unowned,
        _ => SkillState::Unsafe,
    }
}

impl Engine<'_> {
    /// `cbm_warn_codex_skill_conflict`.
    fn warn_codex_skill_conflict(&mut self, paths: &SkillPaths, reason: &str) {
        let _ = writeln!(
            self.err,
            "warning: Codex skill migration skipped: {reason}; documented_location={} legacy={}",
            paths.canonical_file, paths.legacy_file
        );
    }

    /// `cbm_refresh_codex_managed_skill`.
    fn refresh_codex_managed_skill(
        &mut self,
        paths: &SkillPaths,
        dry_run: bool,
    ) -> bool {
        if dry_run {
            return true;
        }
        let result = text_migrate_owned_document(
            &paths.canonical_file,
            skill_content(),
            &client_config::RELEASED_SKILL_CONTENTS,
        );
        if result == 0 {
            return true;
        }
        self.record_error(
            false,
            "Codex CLI",
            "skill_install",
            &paths.canonical_file,
        );
        false
    }

    /// `cbm_remove_codex_managed_skill`.
    fn remove_codex_managed_skill(
        &mut self,
        skills_dir: &str,
        skill_file: &str,
        dry_run: bool,
        uninstalling: bool,
        operation: &str,
    ) -> bool {
        let state = skill_state(skills_dir, skill_file);
        if state == SkillState::Absent {
            return true;
        }
        if state != SkillState::Managed {
            if state == SkillState::Unowned {
                say!(self, "  preserved non-owned Codex skill: {skill_file}");
            } else if dry_run {
                say!(self, "  preserved unsafe Codex skill path: {skill_file}");
            } else {
                self.record_error(
                    uninstalling,
                    "Codex CLI",
                    operation,
                    skill_file,
                );
            }
            return state == SkillState::Unowned;
        }
        if dry_run {
            say!(self, "  Codex skill: {skill_file} (would remove)");
            return true;
        }
        let removed = text_remove_owned_document_any(
            skill_file,
            skill_content(),
            &client_config::RELEASED_SKILL_CONTENTS,
        );
        if removed == 0
            && skill_state(skills_dir, skill_file) == SkillState::Absent
        {
            if let Some(skill_dir) =
                fit(format!("{skills_dir}/codebase-memory"), BUF_1K)
            {
                client_config::remove_empty_directory(&skill_dir, false);
            }
            return true;
        }
        self.record_error(uninstalling, "Codex CLI", operation, skill_file);
        false
    }

    /// `install_codex_skill`.
    pub(in crate::install) fn install_codex_skill(
        &mut self,
        home: &str,
        config_dir: &str,
        force: bool,
        dry_run: bool,
    ) {
        let Some(paths) = skill_paths_init(home, config_dir) else {
            if !self.planning() {
                self.record_error(false, "Codex CLI", "skill_path", config_dir);
            }
            return;
        };

        let canonical = skill_state(&paths.canonical_dir, &paths.canonical_file);
        let legacy = if paths.same_dir {
            canonical
        } else {
            skill_state(&paths.legacy_dir, &paths.legacy_file)
        };

        if self.planning() {
            if canonical == SkillState::Absent
                && (paths.same_dir
                    || legacy == SkillState::Absent
                    || legacy == SkillState::Managed)
            {
                self.plan_record("Codex CLI", "skill", &paths.canonical_file);
            }
            if !paths.same_dir
                && legacy == SkillState::Managed
                && (canonical == SkillState::Absent
                    || canonical == SkillState::Managed)
            {
                self.plan_record(
                    "Codex CLI",
                    "cleanup_skill",
                    &paths.legacy_file,
                );
            }
            return;
        }

        if paths.same_dir {
            if canonical == SkillState::Unsafe {
                self.record_error(
                    false,
                    "Codex CLI",
                    "skill_install",
                    &paths.canonical_file,
                );
                return;
            }
            if !force && canonical == SkillState::Unowned {
                say!(
                    self,
                    "  preserved non-owned Codex skill: {}",
                    paths.canonical_file
                );
                return;
            }
            self.install_agent_skill(
                "Codex CLI",
                &paths.canonical_dir,
                force,
                dry_run,
            );
            if !self.refresh_codex_managed_skill(&paths, dry_run) {
                return;
            }
            if !dry_run
                && skill_state(&paths.canonical_dir, &paths.canonical_file)
                    != SkillState::Managed
            {
                self.record_error(
                    false,
                    "Codex CLI",
                    "skill_install",
                    &paths.canonical_file,
                );
            }
            return;
        }

        if canonical == SkillState::Unsafe {
            if dry_run {
                self.warn_codex_skill_conflict(
                    &paths,
                    "the canonical skill path is unsafe",
                );
            } else {
                self.record_error(
                    false,
                    "Codex CLI",
                    "skill_install",
                    &paths.canonical_file,
                );
            }
            return;
        }
        if legacy == SkillState::Unsafe {
            if force && !dry_run {
                self.record_error(
                    false,
                    "Codex CLI",
                    "legacy_skill_migration",
                    &paths.legacy_file,
                );
            } else {
                self.warn_codex_skill_conflict(
                    &paths,
                    "the legacy skill path is unsafe",
                );
            }
            return;
        }

        if !force && legacy == SkillState::Unowned {
            self.warn_codex_skill_conflict(
                &paths,
                "the legacy skill is not installer-owned",
            );
            return;
        }
        if !force && canonical == SkillState::Unowned {
            if legacy == SkillState::Managed {
                self.warn_codex_skill_conflict(
                    &paths,
                    "the canonical skill is not installer-owned",
                );
            } else {
                say!(
                    self,
                    "  preserved non-owned Codex skill: {}",
                    paths.canonical_file
                );
            }
            return;
        }

        let mut remove_legacy = legacy == SkillState::Managed;
        if force && legacy == SkillState::Unowned {
            remove_legacy = true;
            if dry_run {
                say!(
                    self,
                    "  legacy Codex skill: {} (would replace for migration)",
                    paths.legacy_file
                );
            } else {
                let replaced = client_config::install_skills(
                    &paths.legacy_dir,
                    true,
                    false,
                );
                say!(
                    self,
                    "  legacy Codex skill: {} ({replaced} updated for migration)",
                    paths.legacy_file
                );
                if skill_state(&paths.legacy_dir, &paths.legacy_file)
                    != SkillState::Managed
                {
                    self.record_error(
                        false,
                        "Codex CLI",
                        "legacy_skill_migration",
                        &paths.legacy_file,
                    );
                    return;
                }
            }
        }

        if force || canonical == SkillState::Absent {
            self.install_agent_skill(
                "Codex CLI",
                &paths.canonical_dir,
                force,
                dry_run,
            );
        } else {
            say!(self, "  skill: {} (0 installed)", paths.canonical_file);
        }

        if dry_run {
            if remove_legacy {
                say!(
                    self,
                    "  legacy Codex skill: {} (would remove after canonical install)",
                    paths.legacy_file
                );
            }
            return;
        }
        if !self.refresh_codex_managed_skill(&paths, false) {
            return;
        }
        if skill_state(&paths.canonical_dir, &paths.canonical_file)
            != SkillState::Managed
        {
            self.record_error(
                false,
                "Codex CLI",
                "skill_install",
                &paths.canonical_file,
            );
            return;
        }
        if remove_legacy
            && self.remove_codex_managed_skill(
                &paths.legacy_dir,
                &paths.legacy_file,
                false,
                false,
                "legacy_skill_cleanup",
            )
        {
            say!(
                self,
                "  legacy Codex skill: {} (removed)",
                paths.legacy_file
            );
        }
    }

    /// `uninstall_codex_skills`.
    pub(in crate::install) fn uninstall_codex_skills(
        &mut self,
        home: &str,
        config_dir: &str,
        dry_run: bool,
    ) {
        let Some(paths) = skill_paths_init(home, config_dir) else {
            if !dry_run {
                self.record_error(true, "Codex CLI", "skill_path", config_dir);
            }
            return;
        };

        // Only a skill that was managed before the call counts as removed.
        let mut removed = 0;
        let managed = skill_state(&paths.canonical_dir, &paths.canonical_file)
            == SkillState::Managed;
        if self.remove_codex_managed_skill(
            &paths.canonical_dir,
            &paths.canonical_file,
            dry_run,
            true,
            "skill_uninstall",
        ) && managed
        {
            removed += 1;
        }

        if !paths.same_dir {
            let managed = skill_state(&paths.legacy_dir, &paths.legacy_file)
                == SkillState::Managed;
            if self.remove_codex_managed_skill(
                &paths.legacy_dir,
                &paths.legacy_file,
                dry_run,
                true,
                "legacy_skill_uninstall",
            ) && managed
            {
                removed += 1;
            }
        }
        say!(
            self,
            "  Codex CLI skills: {removed} {}",
            super::shared::removed_word(dry_run)
        );
    }
}

#[cfg(test)]
#[path = "codex_skill_test.rs"]
mod tests;
