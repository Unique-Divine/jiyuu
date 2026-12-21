use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use super::commands::update_fallback;

const TOOL: &str = "github:Unique-Divine/jiyuu";
const UPGRADE: &[&str] = &["upgrade", "--no-prune", TOOL];

pub(super) fn system(
    args: &[&[u8]],
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<i32> {
    let exe = std::env::current_exe().and_then(|path| path.canonicalize());
    let data = std::env::var_os("MISE_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_DATA_HOME")
                .map(|p| PathBuf::from(p).join("mise"))
        })
        .or_else(|| {
            super::engine::home_dir()
                .map(|p| PathBuf::from(p).join(".local/share/mise"))
        });
    run(
        args,
        exe.as_deref().ok(),
        data.as_deref(),
        |program, args| Command::new(program).args(args).output(),
        out,
        err,
    )
}

const HELP: &str = concat!(
    "Usage: mori update [--dry-run]\n\n",
    "Upgrades Mori through mise when mise manages the running binary. It runs\n",
    "`mise upgrade --no-prune github:Unique-Divine/jiyuu`, which installs the\n",
    "newest version the pin in your mise config allows and leaves that config\n",
    "alone. `--no-prune` keeps the old version on disk, so the old executable\n",
    "can stop its daemon afterwards. The next call starts a daemon from the\n",
    "new binary. A daemon that still has committed clients refuses to stop.\n",
    "The command then prints the stop command to run later and exits 1.\n\n",
    "A binary that mise does not manage gets the manual upgrade steps and\n",
    "exit status 1.\n\n",
    "Options:\n",
    "  --dry-run     Print the commands without running them\n",
    "  -h, --help    Show this help and exit\n",
);

enum Request<'a> {
    Help,
    Run { dry_run: bool },
    Unsupported(&'a [u8]),
}

/// `args` is the command line after the program name. `--profile` is the
/// only global option the other commands accept before their name.
fn request<'a>(args: &[&'a [u8]]) -> Request<'a> {
    let mut args = args.iter().copied();
    loop {
        match args.next() {
            Some(b"update") => break,
            Some(b"--profile") => {}
            other => return Request::Unsupported(other.unwrap_or_default()),
        }
    }
    let mut dry_run = false;
    for arg in args {
        match arg {
            b"--dry-run" => dry_run = true,
            b"--help" | b"-h" => return Request::Help,
            _ => return Request::Unsupported(arg),
        }
    }
    Request::Run { dry_run }
}

/// The install directory `mise where` printed, or why there is none.
fn install_dir(result: &io::Result<Output>) -> Result<PathBuf, String> {
    let output = match result {
        Ok(output) => output,
        Err(error) => return Err(spawn_error("mise where", error)),
    };
    if !output.status.success() {
        return Err(format!(
            "mise where failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim_end()
        ));
    }
    let printed = String::from_utf8_lossy(&output.stdout);
    let printed = printed.trim_end_matches(['\r', '\n']);
    let path = Path::new(printed);
    if !path.is_absolute() {
        return Err(format!(
            "mise where printed {printed:?}, which is not an absolute path"
        ));
    }
    path.canonicalize()
        .map_err(|error| format!("mise where printed {printed:?}: {error}"))
}

fn version(dir: &Path) -> std::borrow::Cow<'_, str> {
    dir.file_name().unwrap_or_default().to_string_lossy()
}

fn spawn_error(step: &str, error: &io::Error) -> String {
    if step.starts_with("mise") && error.kind() == io::ErrorKind::NotFound {
        "mise was not found on PATH".to_owned()
    } else {
        format!("{step}: {error}")
    }
}

/// Pass a child's output through and report whether the step succeeded.
/// A child can fail without printing, so the step and status are named here.
fn finish(
    step: &str,
    result: io::Result<Output>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<bool> {
    let output = match result {
        Ok(output) => output,
        Err(error) => {
            writeln!(err, "error: {}", spawn_error(step, &error))?;
            return Ok(false);
        }
    };
    out.write_all(&output.stdout)?;
    err.write_all(&output.stderr)?;
    if !output.status.success() {
        writeln!(err, "error: {step} failed ({})", output.status)?;
    }
    Ok(output.status.success())
}

fn run(
    args: &[&[u8]],
    exe: Option<&Path>,
    data: Option<&Path>,
    mut command: impl FnMut(&Path, &[&str]) -> io::Result<Output>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<i32> {
    const UNMANAGED: &str = "mise does not manage this Mori binary, \
                             so `mori update` cannot upgrade it.";
    // An argument this command does not know must never start an upgrade.
    let dry_run = match request(args) {
        Request::Help => {
            out.write_all(HELP.as_bytes())?;
            return Ok(0);
        }
        Request::Unsupported(arg) => {
            let reason = format!(
                "error: `mori update` does not support argument {:?}; nothing was upgraded.",
                String::from_utf8_lossy(arg)
            );
            return update_fallback(&reason, err);
        }
        Request::Run { dry_run } => dry_run,
    };
    let Some(exe) = exe else {
        return update_fallback(UNMANAGED, err);
    };
    let mise = Path::new("mise");
    let where_args = ["where", TOOL];
    let active = install_dir(&command(mise, &where_args));
    let owns = active.as_deref().is_ok_and(|path| {
        path.parent().is_some_and(|root| exe.starts_with(root))
    }) || data
        .and_then(|root| root.join("installs").canonicalize().ok())
        .is_some_and(|root| exe.starts_with(root));
    if !owns {
        return update_fallback(UNMANAGED, err);
    }
    let active = match active {
        Ok(active) => active,
        Err(reason) => {
            writeln!(err, "error: {reason}")?;
            writeln!(
                err,
                "error: cannot determine the active Mori installation"
            )?;
            return Ok(1);
        }
    };
    if dry_run {
        writeln!(
            out,
            "mise upgrade --no-prune {TOOL}\nmise where {TOOL}\n\
             If the version changes, run the old executable: {exe:?} daemon stop"
        )?;
        return Ok(0);
    }
    // Keep the old executable available for the daemon stop after the upgrade.
    if !finish("mise upgrade", command(mise, UPGRADE), out, err)? {
        return Ok(1);
    }
    let after = match install_dir(&command(mise, &where_args)) {
        Ok(after) => after,
        Err(reason) => {
            writeln!(err, "error: {reason}")?;
            writeln!(
                err,
                "error: cannot determine the upgraded Mori installation"
            )?;
            return Ok(1);
        }
    };
    if active == after {
        writeln!(
            out,
            "Mori is already current at {} within the configured pin.",
            version(&after)
        )?;
        writeln!(
            out,
            "To change the pin, edit this line in your mise config:"
        )?;
        writeln!(
            out,
            "  \"{TOOL}\" = {{ version = \"<x.y.z>\", version_prefix = \"mori/v\" }}"
        )?;
        return Ok(0);
    }
    writeln!(
        out,
        "Mori upgraded from {} to {}.",
        version(&active),
        version(&after)
    )?;
    let stop = command(exe, &["daemon", "stop"]);
    if finish("stopping the old Mori daemon", stop, out, err)? {
        return Ok(0);
    }
    // A retry of `mori update` finds nothing to upgrade and cannot stop the
    // old daemon, so name the command that finishes the handoff.
    writeln!(
        err,
        "The upgrade completed, but the old daemon is still running. Close the\n\
         sessions that use it, then run:\n\n  {exe:?} daemon stop"
    )?;
    Ok(1)
}

#[cfg(test)]
#[path = "update_test.rs"]
mod tests;
