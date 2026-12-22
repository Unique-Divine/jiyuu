use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use super::commands::update_fallback;

const TOOL: &str = "github:Unique-Divine/jiyuu";
const UPGRADE: &[&str] = &["upgrade", "--no-prune", TOOL];

pub(super) fn system(
    dry_run: bool,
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
            super::engine::home_path().map(|p| p.join(".local/share/mise"))
        });
    run(
        dry_run,
        exe.as_deref().ok(),
        data.as_deref(),
        |program, args| Command::new(program).args(args).output(),
        out,
        err,
    )
}

/// The install directory `mise where` printed, or why there is none.
fn install_dir(result: &io::Result<Output>) -> Result<PathBuf, String> {
    let output = match result {
        Ok(output) => output,
        Err(error) => return Err(spawn_error("mise where", error)),
    };
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        let said = said.trim_end();
        let colon = if said.is_empty() { "" } else { ": " };
        return Err(format!(
            "mise where failed ({}){colon}{said}",
            output.status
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

/// Pass a child's output through. A child can fail without printing, so
/// the step and its status are named here.
fn relay(
    step: &str,
    result: &io::Result<Output>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<()> {
    let output = match result {
        Ok(output) => output,
        Err(error) => {
            return writeln!(err, "error: {}", spawn_error(step, error));
        }
    };
    // A stdout that cannot be written must not hide the errors.
    let wrote = out.write_all(&output.stdout);
    err.write_all(&output.stderr)?;
    if !output.status.success() {
        writeln!(err, "error: {step} failed ({})", output.status)?;
    }
    wrote
}

fn succeeded(result: &io::Result<Output>) -> bool {
    result.as_ref().is_ok_and(|output| output.status.success())
}

fn run(
    dry_run: bool,
    exe: Option<&Path>,
    data: Option<&Path>,
    mut command: impl FnMut(&Path, &[&str]) -> io::Result<Output>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<i32> {
    let Some(exe) = exe else {
        return update_fallback(err);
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
        return update_fallback(err);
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
            "Ran:\n  mise where {TOOL}\n\
             An upgrade would run:\n  mise upgrade --no-prune {TOOL}\n  \
             mise where {TOOL}\n\
             and, if the version changes, the old executable:\n  \
             {exe:?} daemon stop"
        )?;
        return Ok(0);
    }
    // Keep the old executable available for the daemon stop after the upgrade.
    let upgrade = command(mise, UPGRADE);
    // A failed write must not skip the steps after a successful upgrade, so
    // it is held until the handoff is done.
    let printed = relay("mise upgrade", &upgrade, out, err);
    if !succeeded(&upgrade) {
        printed?;
        return Ok(1);
    }
    let after = match install_dir(&command(mise, &where_args)) {
        Ok(after) => after,
        Err(reason) => {
            writeln!(
                err,
                "error: {reason}\n\
                 `mise upgrade` succeeded, but the selected Mori version \
                 could not be verified.\n\
                 If the version changed, stop the old daemon with:\n\n  \
                 {exe:?} daemon stop"
            )?;
            return printed.map(|()| 1);
        }
    };
    if active == after {
        printed?;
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
    let stop = command(exe, &["daemon", "stop"]);
    // The stdout error stays held until stderr has the way to finish.
    let said = printed.and_then(|()| {
        writeln!(
            out,
            "Mori upgraded from {} to {}.",
            version(&active),
            version(&after)
        )
    });
    if matches!(&stop, Err(error) if error.kind() == io::ErrorKind::NotFound) {
        // The new binary's `daemon stop` reaches the same daemon endpoint.
        writeln!(
            err,
            "error: the old Mori executable {exe:?} no longer exists, so it \
             could not stop its daemon.\n\
             A daemon from the old version may still be running. `mori daemon \
             stop` from the new\nversion stops it once no session uses it."
        )?;
        return said.map(|()| 1);
    }
    let relayed = relay("stopping the old Mori daemon", &stop, out, err);
    if succeeded(&stop) {
        return said.and(relayed).map(|()| 0);
    }
    // A retry of `mori update` finds nothing to upgrade and cannot stop the
    // old daemon, so name the command that finishes the handoff.
    writeln!(
        err,
        "The upgrade completed, but the old daemon is still running. Close the\n\
         sessions that use it, then run:\n\n  {exe:?} daemon stop"
    )?;
    said.and(relayed).map(|()| 1)
}

#[cfg(test)]
#[path = "update_test.rs"]
mod tests;
