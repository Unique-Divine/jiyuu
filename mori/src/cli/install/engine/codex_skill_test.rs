use super::*;
use crate::install::plan::Plan;

fn scratch(name: &str) -> String {
    let path = std::env::temp_dir().join(format!(
        "mori-codex-skill-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path.to_str().unwrap().to_owned()
}

#[test]
fn paths_need_a_home_a_config_dir_and_room() {
    assert!(skill_paths_init("".as_ref(), "/h/.codex").is_none());
    assert!(skill_paths_init("/h".as_ref(), "").is_none());
    assert!(
        skill_paths_init("a".repeat(BUF_1K).as_ref(), "/h/.codex").is_none()
    );
    // The directory fits and the file under it does not.
    let long = format!("/{}", "a".repeat(BUF_1K - 20));
    assert!(skill_paths_init("/h".as_ref(), &long).is_none());

    let paths = skill_paths_init("/h".as_ref(), "/h/.codex").unwrap();
    assert_eq!(paths.canonical_dir, Path::new("/h/.agents/skills"));
    assert_eq!(paths.legacy_dir, Path::new("/h/.codex/skills"));
    assert_eq!(
        paths.canonical_file,
        Path::new("/h/.agents/skills/codebase-memory/SKILL.md")
    );
    assert_eq!(
        paths.legacy_file,
        Path::new("/h/.codex/skills/codebase-memory/SKILL.md")
    );
    assert!(!paths.same_dir);
    assert!(
        skill_paths_init("/h".as_ref(), "/h/.agents")
            .unwrap()
            .same_dir
    );
}

#[cfg(unix)]
#[test]
fn a_linked_config_dir_is_the_same_skill_dir() {
    let home = scratch("linked");
    std::fs::create_dir_all(format!("{home}/.agents/skills")).unwrap();
    std::os::unix::fs::symlink(
        format!("{home}/.agents"),
        format!("{home}/.codex"),
    )
    .unwrap();
    let paths =
        skill_paths_init(home.as_ref(), &format!("{home}/.codex")).unwrap();
    assert!(paths.same_dir);
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn state_is_absent_or_unsafe_before_content_is_read() {
    let home = scratch("state");
    let dir = format!("{home}/skills");
    let file = format!("{dir}/codebase-memory/SKILL.md");
    assert_eq!(skill_state(&dir, &file), SkillState::Absent);
    assert_eq!(skill_state(&"a".repeat(BUF_1K), &file), SkillState::Unsafe);

    // The skill directory exists and the file does not.
    std::fs::create_dir_all(format!("{dir}/codebase-memory")).unwrap();
    assert_eq!(skill_state(&dir, &file), SkillState::Absent);
    // A directory where the file belongs.
    std::fs::create_dir(&file).unwrap();
    assert_eq!(skill_state(&dir, &file), SkillState::Unsafe);

    // A file where the skill directory belongs.
    let blocked = format!("{home}/blocked");
    std::fs::create_dir_all(&blocked).unwrap();
    std::fs::write(format!("{blocked}/codebase-memory"), "x").unwrap();
    assert_eq!(
        skill_state(&blocked, &format!("{blocked}/codebase-memory/SKILL.md")),
        SkillState::Unsafe
    );
    std::fs::remove_dir_all(home).unwrap();
}

#[cfg(unix)]
#[test]
fn a_linked_skill_directory_is_unsafe() {
    let home = scratch("link-state");
    let dir = format!("{home}/skills");
    std::fs::create_dir_all(format!("{home}/elsewhere")).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(
        format!("{home}/elsewhere"),
        format!("{dir}/codebase-memory"),
    )
    .unwrap();
    assert_eq!(
        skill_state(&dir, &format!("{dir}/codebase-memory/SKILL.md")),
        SkillState::Unsafe
    );
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn plan_records_the_canonical_skill_when_nothing_is_installed() {
    let home = scratch("plan");
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.plan = Some(Plan::default());
    engine.install_codex_skill(
        home.as_ref(),
        &format!("{home}/.codex"),
        false,
        false,
    );
    // A path that cannot be built records nothing and is no error in a plan.
    engine.install_codex_skill(home.as_ref(), "", false, false);
    assert_eq!(engine.install_errors, 0);
    let json = engine.plan.take().unwrap().json(&[]).unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        value["skill_files_planned"],
        serde_json::json!([format!(
            "{home}/.agents/skills/codebase-memory/SKILL.md"
        )])
    );
    assert_eq!(value["cleanup_actions_planned"], serde_json::json!([]));
    assert!(out.is_empty() && err.is_empty());
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn unsafe_skill_paths_warn_in_a_dry_run_and_fail_a_real_install() {
    let home = scratch("unsafe");
    let config_dir = format!("{home}/.codex");
    let canonical = format!("{home}/.agents/skills/codebase-memory/SKILL.md");
    let legacy = format!("{config_dir}/skills/codebase-memory/SKILL.md");
    std::fs::create_dir_all(format!("{config_dir}/skills")).unwrap();
    std::fs::write(format!("{config_dir}/skills/codebase-memory"), "x").unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.install_codex_skill(home.as_ref(), &config_dir, false, false);
    engine.install_codex_skill(home.as_ref(), &config_dir, true, true);
    assert_eq!(engine.install_errors, 0);
    engine.install_codex_skill(home.as_ref(), &config_dir, true, false);
    assert_eq!(engine.install_errors, 1);

    std::fs::create_dir_all(&canonical).unwrap();
    engine.install_codex_skill(home.as_ref(), &config_dir, false, true);
    assert_eq!(engine.install_errors, 1);
    engine.install_codex_skill(home.as_ref(), &config_dir, false, false);
    engine.install_codex_skill(home.as_ref(), "", false, false);
    assert_eq!(engine.install_errors, 3);

    let legacy_warning = format!(
        "warning: Codex skill migration skipped: the legacy skill path is \
         unsafe; documented_location={canonical} legacy={legacy}\n"
    );
    assert_eq!(
        String::from_utf8(err).unwrap(),
        format!(
            "{legacy_warning}{legacy_warning}\
             error: agent_config agent=Codex CLI op=legacy_skill_migration \
             path={legacy} (target: does not exist or cannot be inspected)\n\
             warning: Codex skill migration skipped: the canonical skill path \
             is unsafe; documented_location={canonical} legacy={legacy}\n\
             error: agent_config agent=Codex CLI op=skill_install \
             path={canonical} (target: directory, {size} bytes)\n\
             error: agent_config agent=Codex CLI op=skill_path path=\n",
            size = std::fs::metadata(&canonical).unwrap().len()
        )
    );
    assert!(out.is_empty());
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn uninstall_counts_nothing_when_no_skill_is_installed() {
    let home = scratch("uninstall");
    let config_dir = format!("{home}/.codex");
    let blocked = format!("{config_dir}/skills/codebase-memory");
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.uninstall_codex_skills(home.as_ref(), &config_dir, false);
    engine.uninstall_codex_skills(home.as_ref(), "", true);
    assert_eq!(engine.uninstall_errors, 0);
    engine.uninstall_codex_skills(home.as_ref(), "", false);
    assert_eq!(engine.uninstall_errors, 1);

    std::fs::create_dir_all(format!("{config_dir}/skills")).unwrap();
    std::fs::write(&blocked, "x").unwrap();
    engine.uninstall_codex_skills(home.as_ref(), &config_dir, true);
    assert_eq!(engine.uninstall_errors, 1);
    engine.uninstall_codex_skills(home.as_ref(), &config_dir, false);
    assert_eq!(engine.uninstall_errors, 2);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!(
            "  Codex CLI skills: 0 removed\n\
             \x20 preserved unsafe Codex skill path: {blocked}/SKILL.md\n\
             \x20 Codex CLI skills: 0 would be removed\n\
             \x20 Codex CLI skills: 0 removed\n"
        )
    );
    assert_eq!(
        String::from_utf8(err).unwrap(),
        format!(
            "error: agent_config agent=Codex CLI op=skill_path path=\n\
             error: agent_config agent=Codex CLI op=legacy_skill_uninstall \
             path={blocked}/SKILL.md \
             (target: does not exist or cannot be inspected)\n"
        )
    );
    std::fs::remove_dir_all(home).unwrap();
}
