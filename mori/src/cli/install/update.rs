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

fn install_dir(output: &Output) -> Option<PathBuf> {
    if !output.status.success() {
        return None;
    }
    let path = std::str::from_utf8(&output.stdout)
        .ok()?
        .trim_end_matches(['\r', '\n']);
    let path = Path::new(path);
    path.is_absolute()
        .then(|| path.canonicalize().ok())
        .flatten()
}

fn run(
    args: &[&[u8]],
    exe: Option<&Path>,
    data: Option<&Path>,
    mut command: impl FnMut(&Path, &[&str]) -> io::Result<Output>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<i32> {
    // Previously ignored options only printed the manual upgrade steps.
    // Do not let an unsupported option trigger an upgrade.
    if args.iter().any(|arg| *arg != b"--dry-run") {
        return update_fallback(err);
    }
    if !args.is_empty() {
        writeln!(
            out,
            "mise where {TOOL}\nmise upgrade --no-prune {TOOL}\nmise where {TOOL}"
        )?;
        writeln!(
            out,
            "If the version changes, run the old executable: {:?} daemon stop",
            exe.unwrap_or_else(|| Path::new("mori"))
        )?;
        return Ok(0);
    }
    let Some(exe) = exe else {
        return update_fallback(err);
    };
    let mise = Path::new("mise");
    let where_args = ["where", TOOL];
    let before = command(mise, &where_args);
    let active = before.as_ref().ok().and_then(install_dir);
    let owns = active.as_deref().is_some_and(|path| {
        path.parent().is_some_and(|root| exe.starts_with(root))
    }) || data
        .and_then(|root| root.join("installs").canonicalize().ok())
        .is_some_and(|root| exe.starts_with(root));
    if !owns {
        return update_fallback(err);
    }
    let Some(active) = active else {
        match before {
            Ok(result) => err.write_all(&result.stderr)?,
            Err(error) => writeln!(err, "error: mise where: {error}")?,
        }
        writeln!(err, "error: cannot determine the active Mori installation")?;
        return Ok(1);
    };
    // Keep the old executable available for the daemon stop after the upgrade.
    let result = match command(mise, UPGRADE) {
        Ok(result) => result,
        Err(error) => {
            writeln!(err, "error: mise upgrade: {error}")?;
            return Ok(1);
        }
    };
    out.write_all(&result.stdout)?;
    err.write_all(&result.stderr)?;
    if !result.status.success() {
        return Ok(1);
    }
    let result = match command(mise, &where_args) {
        Ok(result) => result,
        Err(error) => {
            writeln!(err, "error: mise where: {error}")?;
            return Ok(1);
        }
    };
    err.write_all(&result.stderr)?;
    let Some(after) = install_dir(&result) else {
        writeln!(
            err,
            "error: cannot determine the upgraded Mori installation"
        )?;
        return Ok(1);
    };
    if active == after {
        let version = after.file_name().unwrap_or_default().to_string_lossy();
        writeln!(
            out,
            "Mori is already current at {version} within the configured pin."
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
    let result = match command(exe, &["daemon", "stop"]) {
        Ok(result) => result,
        Err(error) => {
            writeln!(err, "error: stopping the old Mori daemon: {error}")?;
            return Ok(1);
        }
    };
    out.write_all(&result.stdout)?;
    err.write_all(&result.stderr)?;
    Ok(i32::from(!result.status.success()))
}

#[cfg(test)]
#[path = "update_test.rs"]
mod tests;
