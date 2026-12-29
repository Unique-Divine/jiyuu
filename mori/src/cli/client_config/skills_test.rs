use std::fs;
use std::path::Path;

use super::super::test_support::{Scratch, read};
use super::super::text::SKILL_COUNT;
use super::*;

fn skills_dir(scratch: &Scratch) -> String {
    scratch.path(".claude/skills")
}

// cli_skill_creation
#[test]
fn skill_creation() {
    let scratch = Scratch::new();
    let dir = skills_dir(&scratch);
    assert_eq!(install_skills(&dir, false, false), SKILL_COUNT);
    for skill in &SKILLS {
        let data = read(&format!("{dir}/{}/SKILL.md", skill.name));
        assert!(data.starts_with("---\n"));
        assert!(data.contains(skill.name));
    }
}

// cli_skill_idempotent
#[test]
fn skill_idempotent() {
    let scratch = Scratch::new();
    let dir = skills_dir(&scratch);
    install_skills(&dir, false, false);
    assert_eq!(install_skills(&dir, false, false), 0);
    for skill in &SKILLS {
        assert!(Path::new(&format!("{dir}/{}/SKILL.md", skill.name)).exists());
    }
}

// cli_skill_force_overwrite
#[test]
fn skill_force_overwrite() {
    let scratch = Scratch::new();
    let dir = skills_dir(&scratch);
    install_skills(&dir, false, false);
    assert_eq!(install_skills(&dir, true, false), SKILL_COUNT);
}

// cli_skills_reject_symlink_and_preserve_unowned_content
#[cfg(unix)]
#[test]
fn skills_reject_symlink_and_preserve_unowned_content() {
    let scratch = Scratch::new();
    let dir = scratch.mkdir("skills");
    let sentinel = "user-owned sentinel\n";
    let target_file = scratch.write("user-target/SKILL.md", sentinel);
    let skill_path = format!("{dir}/codebase-memory");
    std::os::unix::fs::symlink(scratch.path("user-target"), &skill_path)
        .unwrap();

    assert_eq!(install_skills(&dir, true, false), 0);
    assert_eq!(read(&target_file), sentinel);
    assert_eq!(remove_skills(&dir, false), 0);
    assert_eq!(read(&target_file), sentinel);
    fs::remove_file(&skill_path).unwrap();

    let skill_file = scratch.write("skills/codebase-memory/SKILL.md", sentinel);
    assert_eq!(install_skills(&dir, false, false), 0);
    assert_eq!(remove_skills(&dir, false), 0);
    assert_eq!(read(&skill_file), sentinel);
}

// cli_legacy_skill_cleanup_rejects_links_and_user_content
#[cfg(unix)]
#[test]
fn legacy_skill_cleanup_rejects_links_and_user_content() {
    let scratch = Scratch::new();
    let dir = scratch.mkdir("skills");
    let sentinel = "user-owned legacy target\n";
    let target_file = scratch.write("user-target/sentinel.txt", sentinel);
    let legacy_link = format!("{dir}/codebase-memory-exploring");
    std::os::unix::fs::symlink(scratch.path("user-target"), &legacy_link)
        .unwrap();

    install_skills(&dir, false, false);
    assert_eq!(read(&target_file), sentinel);
    fs::remove_file(&legacy_link).unwrap();

    let old_file =
        scratch.write("skills/codebase-memory-tracing/user-notes.md", sentinel);
    install_skills(&dir, false, false);
    assert_eq!(read(&old_file), sentinel);

    std::os::unix::fs::symlink(
        scratch.path("user-target"),
        format!("{dir}/codebase-memory-mcp"),
    )
    .unwrap();
    assert!(!remove_old_monolithic_skill(&dir, false));
    assert_eq!(read(&target_file), sentinel);
}

// cli_uninstall_removes_skills
#[test]
fn uninstall_removes_skills() {
    let scratch = Scratch::new();
    let dir = skills_dir(&scratch);
    install_skills(&dir, false, false);
    assert_eq!(remove_skills(&dir, false), SKILL_COUNT);
    for skill in &SKILLS {
        assert!(!Path::new(&format!("{dir}/{}", skill.name)).exists());
    }
}

// cli_remove_old_monolithic_skill
#[test]
fn remove_old_monolithic_skill_removes_an_empty_directory() {
    let scratch = Scratch::new();
    let old_dir = scratch.mkdir(".claude/skills/codebase-memory-mcp");
    assert!(remove_old_monolithic_skill(&skills_dir(&scratch), false));
    assert!(!Path::new(&old_dir).exists());
}

// cli_install_dry_run
#[test]
fn install_dry_run() {
    let scratch = Scratch::new();
    let dir = skills_dir(&scratch);
    assert_eq!(install_skills(&dir, false, true), SKILL_COUNT);
    for skill in &SKILLS {
        assert!(!Path::new(&format!("{dir}/{}/SKILL.md", skill.name)).exists());
    }
}

// cli_uninstall_dry_run
#[test]
fn uninstall_dry_run() {
    let scratch = Scratch::new();
    let dir = skills_dir(&scratch);
    install_skills(&dir, false, false);
    assert_eq!(remove_skills(&dir, true), SKILL_COUNT);
    for skill in &SKILLS {
        assert!(Path::new(&format!("{dir}/{}/SKILL.md", skill.name)).exists());
    }
}

// cli_install_and_uninstall
#[test]
fn install_and_uninstall() {
    let scratch = Scratch::new();
    let dir = skills_dir(&scratch);
    assert_eq!(install_skills(&dir, false, false), SKILL_COUNT);
    for skill in &SKILLS {
        assert!(Path::new(&format!("{dir}/{}/SKILL.md", skill.name)).exists());
    }
    assert_eq!(remove_skills(&dir, false), SKILL_COUNT);
    for skill in &SKILLS {
        assert!(!Path::new(&format!("{dir}/{}", skill.name)).exists());
    }
}
