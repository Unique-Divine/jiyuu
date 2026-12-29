//! Test fixture: runs a test body in a child copy of the test program whose
//! environment holds only a scratch HOME, so the engine never resolves a
//! path under the real one and no test changes this process's environment.

use super::Engine;
use crate::clients::detect_agents;
use std::path::Path;
use std::process::Command;

const CHILD_HOME: &str = "MORI_ENGINE_SANDBOX_HOME";

/// The scratch home of this child, once its environment is proven to be the
/// one `isolated` builds: `HOME` is the marker's directory, that directory
/// is the scratch home the parent process made for this test, every variable
/// the parent sets has the parent's value, and nothing else came through.
fn child_home(
    vars: &[(String, String)],
    test: &str,
    envs: &[(&str, &str)],
    temp: &Path,
    parent: Option<u32>,
) -> Result<String, String> {
    let get = |name: &str| {
        vars.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    let home = get(CHILD_HOME).unwrap_or_default();
    if get("HOME") != Some(home) {
        return Err("HOME is not the sandbox home".into());
    }
    let path = Path::new(home);
    let made_by_parent = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("mori-engine-"))
        .and_then(|name| {
            name.strip_suffix(&format!("-{}", test.replace("::", "-")))
        })
        .and_then(|pid| pid.parse::<u32>().ok())
        .is_some_and(|pid| parent.is_none_or(|parent| parent == pid));
    if path.parent() != Some(temp)
        || !made_by_parent
        || !path.join("bin").is_dir()
    {
        return Err(format!("HOME={home} is not this test's scratch home"));
    }
    let mut expected = vec![
        ("HOME", home.to_owned()),
        ("PATH", format!("{home}/bin")),
        ("TMPDIR", temp.to_string_lossy().into_owned()),
        (CHILD_HOME, home.to_owned()),
    ];
    for (key, value) in envs {
        expected.retain(|(name, _)| name != key);
        expected.push((key, value.replace("{home}", home)));
    }
    for (key, value) in &expected {
        if get(key) != Some(value) {
            return Err(format!("{key} is not what the parent set"));
        }
    }
    // Other systems may add variables of their own to a cleared environment.
    if cfg!(target_os = "linux")
        && let Some((key, _)) = vars
            .iter()
            .find(|(key, _)| !expected.iter().any(|(name, _)| name == key))
    {
        return Err(format!("{key} was inherited"));
    }
    Ok(home.to_owned())
}

/// The value with each U+FFFD set as the byte 0xE9, which is not UTF-8. The
/// child reads its variables lossily, so it sees the U+FFFD again.
#[cfg(unix)]
fn not_utf8(value: String) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt;
    let mut bytes = Vec::new();
    for part in value.split('\u{fffd}') {
        bytes.extend_from_slice(part.as_bytes());
        bytes.push(0xff);
    }
    bytes.pop();
    std::ffi::OsString::from_vec(bytes)
}

#[cfg(not(unix))]
fn not_utf8(value: String) -> String {
    value
}

/// Runs `body` with a fresh scratch home. `envs` are set for the body, with
/// `{home}` in a value replaced by the scratch home, and on Unix a U+FFFD
/// set as a byte that is not UTF-8. `PATH` is an empty directory
/// `{home}/bin` unless `envs` sets it.
pub(in crate::install) fn isolated(
    envs: &[(&str, &str)],
    body: impl FnOnce(&str),
) {
    let thread = std::thread::current();
    let name = thread.name().expect("the test thread has the test's name");
    if std::env::var_os(CHILD_HOME).is_some() {
        let vars: Vec<_> = std::env::vars_os()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
            .collect();
        #[cfg(unix)]
        let parent = Some(std::os::unix::process::parent_id());
        #[cfg(not(unix))]
        let parent = None;
        match child_home(&vars, name, envs, &std::env::temp_dir(), parent) {
            Ok(home) => return body(&home),
            Err(why) => panic!("{name} refused to run unsandboxed: {why}"),
        }
    }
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
    // Windows takes its temporary directory from TMP, not TMPDIR.
    #[cfg(windows)]
    child.env("TMP", std::env::temp_dir());
    for (key, value) in envs {
        child.env(key, not_utf8(value.replace("{home}", home)));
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
        // A path that is not UTF-8 prints as its bytes.
        out: String::from_utf8_lossy(&out).into_owned(),
        err: String::from_utf8_lossy(&err).into_owned(),
    }
}

/// `cbm_install_agent_configs(home, binary, force, dry_run)`.
pub(super) fn install(
    home: &(impl AsRef<Path> + ?Sized),
    binary: &str,
    force: bool,
    dry_run: bool,
) -> Pass {
    install_with(home, binary, force, dry_run, None, true)
}

/// The install pass with a `--clients` list and the hooks switch.
pub(super) fn install_with(
    home: &(impl AsRef<Path> + ?Sized),
    binary: &str,
    force: bool,
    dry_run: bool,
    selection: Option<&str>,
    hooks: bool,
) -> Pass {
    pass(selection, hooks, |engine| {
        let ok =
            engine.install_agent_configs(home.as_ref(), binary, force, dry_run);
        (ok, engine.install_errors)
    })
}

/// The agent half of `mori uninstall`: detect, then clean every client.
pub(super) fn uninstall(
    home: &(impl AsRef<Path> + ?Sized),
    binary: &str,
    dry_run: bool,
) -> Pass {
    pass(None, true, |engine| {
        let agents = detect_agents(home);
        engine.uninstall_agent_configs(&agents, home.as_ref(), binary, dry_run);
        (engine.uninstall_errors == 0, engine.uninstall_errors)
    })
}

/// `cbm_build_install_plan_json(home, binary)`.
pub(super) fn plan_json(
    home: &(impl AsRef<Path> + ?Sized),
    binary: &str,
) -> Option<String> {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    Engine::new(&mut out, &mut err).install_plan_json(
        home.as_ref(),
        binary,
        false,
    )
}

/// Writes `text` at `path`, creating the parent directories.
pub(in crate::install) fn write(path: &str, text: &str) {
    if let Some(parent) = Path::new(path).parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text).unwrap();
}

/// The file's text, or the empty string when it cannot be read.
pub(in crate::install) fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[cfg(test)]
#[path = "sandbox_test.rs"]
mod tests;
