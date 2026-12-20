//! Test fixture: runs a test body in a child copy of the test program whose
//! environment holds only a scratch HOME, so the engine never resolves a
//! path under the real one and no test changes this process's environment.

use super::Engine;
use crate::clients::detect_agents;
use std::process::Command;

const CHILD_HOME: &str = "MORI_ENGINE_SANDBOX_HOME";

/// Runs `body` with a fresh scratch home. `envs` are set for the body, with
/// `{home}` in a value replaced by the scratch home. `PATH` is an empty
/// directory `{home}/bin` unless `envs` sets it.
pub(in crate::install) fn isolated(
    envs: &[(&str, &str)],
    body: impl FnOnce(&str),
) {
    if let Ok(home) = std::env::var(CHILD_HOME) {
        return body(&home);
    }
    let thread = std::thread::current();
    let name = thread.name().expect("the test thread has the test's name");
    let home = std::env::temp_dir().join(format!(
        "mori-engine-{}-{}",
        std::process::id(),
        name.replace("::", "-")
    ));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("bin")).unwrap();
    let home = home.to_str().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args([name, "--exact", "--test-threads=1", "--nocapture"])
        .env_clear()
        .env("HOME", home)
        .env("PATH", format!("{home}/bin"))
        .env("TMPDIR", std::env::temp_dir())
        .env(CHILD_HOME, home);
    for (key, value) in envs {
        child.env(key, value.replace("{home}", home));
    }
    let output = child.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let _ = std::fs::remove_dir_all(home);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "the sandboxed body of {name} failed\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// What one engine pass printed and counted.
pub(super) struct Pass {
    pub ok: bool,
    pub out: String,
    pub err: String,
    pub errors: u32,
}

fn pass(
    selection: Option<&str>,
    hooks: bool,
    run: impl FnOnce(&mut Engine) -> (bool, u32),
) -> Pass {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.selection = selection.map(str::to_owned);
    engine.hooks = hooks;
    let (ok, errors) = run(&mut engine);
    Pass {
        ok,
        errors,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
    }
}

/// `cbm_install_agent_configs(home, binary, force, dry_run)`.
pub(super) fn install(
    home: &str,
    binary: &str,
    force: bool,
    dry_run: bool,
) -> Pass {
    install_with(home, binary, force, dry_run, None, true)
}

/// The install pass with a `--clients` list and the hooks switch.
pub(super) fn install_with(
    home: &str,
    binary: &str,
    force: bool,
    dry_run: bool,
    selection: Option<&str>,
    hooks: bool,
) -> Pass {
    pass(selection, hooks, |engine| {
        let ok = engine.install_agent_configs(home, binary, force, dry_run);
        (ok, engine.install_errors)
    })
}

/// The agent half of `mori uninstall`: detect, then clean every client.
pub(super) fn uninstall(home: &str, binary: &str, dry_run: bool) -> Pass {
    pass(None, true, |engine| {
        let agents = detect_agents(home);
        engine.uninstall_agent_configs(&agents, home, binary, dry_run);
        (engine.uninstall_errors == 0, engine.uninstall_errors)
    })
}

/// `cbm_build_install_plan_json(home, binary)`.
pub(super) fn plan_json(home: &str, binary: &str) -> Option<String> {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    Engine::new(&mut out, &mut err).install_plan_json(home, binary, false)
}

/// Writes `text` at `path`, creating the parent directories.
pub(in crate::install) fn write(path: &str, text: &str) {
    if let Some(parent) = std::path::Path::new(path).parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text).unwrap();
}

/// The file's text, or the empty string when it cannot be read.
pub(in crate::install) fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}
