//! Skill directories and the directory helpers the installer shares.

/// `mkdirp`: create a directory and its parents, following only symlinks the
/// user owns.
pub fn mkdirp(path: &str, mode: u32) -> bool {
    let _ = (path, mode);
    todo!()
}

/// `cbm_remove_empty_directory`: true when `path` is an empty directory and
/// was removed, or would be in a dry run.
pub fn remove_empty_directory(path: &str, dry_run: bool) -> bool {
    let _ = (path, dry_run);
    todo!()
}

/// `cbm_install_skills`: the number of skills written, or that a dry run
/// would write.
pub fn install_skills(skills_dir: &str, force: bool, dry_run: bool) -> usize {
    let _ = (skills_dir, force, dry_run);
    todo!()
}

/// `cbm_remove_skills`: the number of skills removed.
pub fn remove_skills(skills_dir: &str, dry_run: bool) -> usize {
    let _ = (skills_dir, dry_run);
    todo!()
}

/// `cbm_remove_old_monolithic_skill`.
pub fn remove_old_monolithic_skill(skills_dir: &str, dry_run: bool) -> bool {
    let _ = (skills_dir, dry_run);
    todo!()
}
