use super::*;

const WITNESS: &str = "MORI_ENGINE_SANDBOX_WITNESS";

fn vars(entries: &[(&str, &str)]) -> Vec<(String, String)> {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

#[test]
fn child_home_accepts_only_the_environment_the_parent_builds() {
    let temp = std::env::temp_dir()
        .join(format!("mori-engine-check-{}", std::process::id()));
    let scratch = temp.join("mori-engine-41-engine-a_test");
    std::fs::create_dir_all(scratch.join("bin")).unwrap();
    let (home, tmp) = (scratch.to_str().unwrap(), temp.to_str().unwrap());
    let bin = format!("{home}/bin");
    let good = [
        ("HOME", home),
        ("PATH", bin.as_str()),
        ("TMPDIR", tmp),
        (CHILD_HOME, home),
        ("CODEX_HOME", bin.as_str()),
    ];
    let check = |entries: &[(&str, &str)], parent| {
        child_home(
            &vars(entries),
            "engine::a_test",
            &[("CODEX_HOME", "{home}/bin")],
            &temp,
            Some(parent),
        )
    };
    assert_eq!(check(&good, 41).as_deref(), Ok(home));

    let with = |key: &str, value: &'static str| {
        good.map(|(name, old)| (name, if name == key { value } else { old }))
    };
    assert!(check(&with("HOME", "/home/someone"), 41).is_err());
    assert!(check(&with("PATH", "/usr/bin"), 41).is_err());
    assert!(check(&with("TMPDIR", "/elsewhere"), 41).is_err());
    assert!(check(&with("CODEX_HOME", "/elsewhere"), 41).is_err());
    // Another process made this directory.
    assert!(check(&good, 42).is_err());
    // A home that is the marker's directory but no scratch home.
    let plain = [("HOME", tmp), (CHILD_HOME, tmp)];
    assert!(check(&plain, 41).is_err());
    if cfg!(target_os = "linux") {
        let mut inherited = good.to_vec();
        inherited.push(("XDG_CONFIG_HOME", "/home/someone/.config"));
        assert!(check(&inherited, 41).is_err());
    }
    std::fs::remove_dir_all(temp).unwrap();
}

/// A child that has the marker but a home that is not a scratch home stops
/// before the body. Its home is a new directory under the temporary
/// directory, so the body could not reach the real home even if it ran.
#[test]
fn a_child_outside_the_sandbox_does_not_run_the_body() {
    if let Some(witness) = std::env::var_os(WITNESS) {
        return isolated(&[], |_| std::fs::write(witness, "ran").unwrap());
    }
    let thread = std::thread::current();
    let name = thread.name().unwrap();
    let home = std::env::temp_dir()
        .join(format!("mori-engine-refusal-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("bin")).unwrap();
    let witness = home.join("witness");
    let output = Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--test-threads=1", "--nocapture"])
        .env_clear()
        .env("HOME", &home)
        .env("PATH", home.join("bin"))
        .env("TMPDIR", std::env::temp_dir())
        .env(CHILD_HOME, &home)
        .env(WITNESS, &witness)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let ran = witness.exists();
    std::fs::remove_dir_all(&home).unwrap();
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("is not this test's scratch home"),
        "{stderr}"
    );
    assert!(!ran, "the body ran outside the sandbox");
}
