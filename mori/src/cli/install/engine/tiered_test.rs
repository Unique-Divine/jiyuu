use super::*;

/// What one step prints, on an engine of its own.
fn printed(step: impl FnOnce(&mut Engine<'_>)) -> String {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    step(&mut engine);
    assert_eq!((engine.install_errors, engine.uninstall_errors), (0, 0));
    assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
    String::from_utf8(out).unwrap()
}

#[test]
fn uninstall_names_only_the_profiles_that_exist() {
    let dir = std::env::temp_dir().join(format!(
        "mori-tiered-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let verify = format!("{}/agents/codebase-memory.md", dir.display());
    let profiles = ProfileSet {
        label: "Qwen Code",
        verify_path: verify.as_ref(),
        binary_path: None,
        legacy_verify_content: None,
        dialect: GraphDialect::Qwen,
        force_handoff: false,
    };
    // Nothing installed: neither run names a profile.
    let uninstall = |dry_run| {
        printed(|engine| {
            engine.uninstall_tiered_agent_profiles(profiles, dry_run)
        })
    };
    assert_eq!(uninstall(true) + &uninstall(false), "");

    let installed =
        printed(|engine| engine.install_tiered_agent_profiles(profiles, false));
    assert_eq!(installed.matches("  agent: ").count(), 3, "{installed}");
    let dry = uninstall(true);
    assert_eq!(
        dry.matches("  Qwen Code agent: would remove owned profile ")
            .count(),
        3,
        "{dry}"
    );
    assert!(std::path::Path::new(&verify).exists());
    let real = uninstall(false);
    assert_eq!(
        real.matches("  Qwen Code agent: removed owned profile ")
            .count(),
        3,
        "{real}"
    );
    assert!(!std::path::Path::new(&verify).exists());
    std::fs::remove_dir_all(dir).unwrap();
}
