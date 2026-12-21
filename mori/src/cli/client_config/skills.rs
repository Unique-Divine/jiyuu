//! Skill directories, and the directory helpers the installer shares.

use std::ffi::{c_char, c_int, c_uint};
use std::fs;
use std::path::Path;

use crate::config_text_edit::{self as text_edit, Ownership, Write};
use crate::ffi_output;

use super::text::{OLD_SKILL_NAMES, SKILLS};

/// Mode of the directories the installer creates.
pub const DIR_PERMS: u32 = 0o750;

unsafe extern "C" {
    fn cbm_mkdir_p_ex(path: *const c_char, mode: c_int, policy: c_uint) -> bool;
}

/// `mkdirp`: create a directory and its parents. Every caller names a place
/// under the user's own configuration, so a symlink the user owns on the way
/// there is followed.
pub fn mkdirp(path: &str, mode: u32) -> bool {
    mkdirp_path(path.as_ref(), mode)
}

pub fn mkdirp_path(path: &std::ffi::OsStr, mode: u32) -> bool {
    let Ok(path) = std::ffi::CString::new(path.as_encoded_bytes()) else {
        return false;
    };
    // SAFETY: path is NUL-terminated. Bit 0 is CBM_MKDIR_FOLLOW_OWNED.
    unsafe { cbm_mkdir_p_ex(ffi_output::c_str(&path), mode as c_int, 1) }
}

// A directory itself, never a link to one. Windows `stat` follows links, and
// removing a directory link there deletes only the link.
fn is_real_directory(path: &Path) -> bool {
    #[cfg(not(windows))]
    let state = fs::symlink_metadata(path);
    #[cfg(windows)]
    let state = fs::metadata(path);
    state.is_ok_and(|state| state.is_dir())
}

/// `cbm_remove_empty_directory`: true when `path` is an empty directory and
/// was removed, or would be in a dry run. Legacy cleanup never deletes a tree
/// it cannot prove it owns.
#[cfg(test)]
pub fn remove_empty_directory(path: &str, dry_run: bool) -> bool {
    remove_empty_directory_path(Path::new(path), dry_run)
}

pub fn remove_empty_directory_path(path: &Path, dry_run: bool) -> bool {
    if !is_real_directory(path) {
        return false;
    }
    let Ok(mut entries) = fs::read_dir(path) else {
        return false;
    };
    entries.next().is_none() && (dry_run || fs::remove_dir(path).is_ok())
}

/// `cbm_install_skills`: the number of skills written, or that a dry run
/// would write. An existing `SKILL.md` is kept unless `force` is set.
#[cfg(test)]
pub fn install_skills(skills_dir: &str, force: bool, dry_run: bool) -> usize {
    install_skills_path(Path::new(skills_dir), force, dry_run)
}

pub fn install_skills_path(
    skills_dir: &Path,
    force: bool,
    dry_run: bool,
) -> usize {
    // Historical files may have been customized, so only empty old
    // directories go.
    for old in OLD_SKILL_NAMES {
        remove_empty_directory_path(&skills_dir.join(old), dry_run);
    }

    let mut count = 0;
    for skill in &SKILLS {
        let skill_path = skills_dir.join(skill.name);
        let file_path = skill_path.join("SKILL.md");
        let blocked = {
            #[cfg(not(windows))]
            let state = fs::symlink_metadata(&skill_path);
            #[cfg(windows)]
            let state = fs::metadata(&skill_path);
            state.is_ok_and(|state| !state.is_dir())
        };
        if blocked || (!force && fs::metadata(&file_path).is_ok()) {
            continue;
        }
        if dry_run {
            count += 1;
            continue;
        }
        if !mkdirp_path(skill_path.as_os_str(), DIR_PERMS) {
            continue;
        }
        let written =
            text_edit::config_path(file_path.as_os_str().as_encoded_bytes())
                .and_then(|path| {
                    text_edit::write_document(
                        path,
                        skill.content.as_bytes(),
                        Write::Overwrite,
                    )
                })
                .is_ok();
        count += usize::from(written);
    }
    count
}

/// `cbm_remove_skills`: the number of skills removed. A `SKILL.md` whose
/// content differs from the current skill is left in place.
pub fn remove_skills(skills_dir: &str, dry_run: bool) -> usize {
    remove_skills_path(Path::new(skills_dir), dry_run)
}

pub fn remove_skills_path(skills_dir: &Path, dry_run: bool) -> usize {
    let mut count = 0;
    for skill in &SKILLS {
        let skill_path = skills_dir.join(skill.name);
        let file_path = skill_path.join("SKILL.md");
        if !is_real_directory(&skill_path) || fs::metadata(&file_path).is_err() {
            continue;
        }
        if dry_run {
            count += 1;
            continue;
        }
        let removed =
            text_edit::config_path(file_path.as_os_str().as_encoded_bytes())
                .and_then(|path| {
                    text_edit::remove_document(
                        path,
                        skill.content.as_bytes(),
                        &[],
                    )
                })
                .is_ok_and(|ownership| ownership == Ownership::Owned);
        if removed {
            // Fails, as intended, while user files remain.
            let _ = fs::remove_dir(&skill_path);
            count += 1;
        }
    }
    count
}

/// `cbm_remove_old_monolithic_skill`: remove the pre-0.6 skill directory
/// when it is empty.
#[cfg(test)]
pub fn remove_old_monolithic_skill(skills_dir: &str, dry_run: bool) -> bool {
    remove_empty_directory(&format!("{skills_dir}/codebase-memory-mcp"), dry_run)
}

#[cfg(test)]
#[path = "skills_test.rs"]
mod tests;
