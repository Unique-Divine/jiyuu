//! Writing and removing the owned hook scripts.

use std::ffi::{CString, OsStr, c_char, c_int, c_uint};
use std::path::Path;

use crate::config_text_edit as text_edit;

use super::super::command::{claude_config_dir_path, config_child_path};
use super::super::{BUF_1K, ClaudeContext, HookError, HookResult, Ownership};
use super::{
    ClaudeScript, build_augment_coverage_script, build_augment_session_script,
    build_current_hook_script, released_hook_scripts,
};

unsafe extern "C" {
    fn cbm_mkdir_p_ex(path: *const c_char, mode: c_int, policy: c_uint) -> bool;
}

/// `CBM_MKDIR_FOLLOW_OWNED`: follow a symlink the invoking user owns.
const MKDIR_FOLLOW_OWNED: c_uint = 1;
/// The mode of an installed script and of the Claude hooks directory.
const SCRIPT_MODE: u32 = 0o755;
/// `DIR_PERMS`, the mode of a parent directory the installer creates.
const DIR_MODE: c_int = 0o750;

fn mkdir_p(path: &OsStr, mode: c_int) -> bool {
    let Ok(path) = CString::new(path.as_encoded_bytes()) else {
        return false;
    };
    // SAFETY: `path` is a NUL-terminated string that outlives the call, and
    // the C function only reads it.
    unsafe { cbm_mkdir_p_ex(path.as_ptr(), mode, MKDIR_FOLLOW_OWNED) }
}

/// The C `ensure_parent_dir`. A path with no directory part needs nothing.
fn ensure_parent_dir(path: &Path) -> HookResult {
    let path = path.as_os_str().as_encoded_bytes();
    if path.is_empty() || path.len() >= BUF_1K {
        return Err(HookError);
    }
    match path.iter().rposition(|byte| matches!(byte, b'/' | b'\\')) {
        None | Some(0) => Ok(()),
        Some(end) => {
            // SAFETY: an ASCII separator lies on an encoded character
            // boundary.
            let parent = unsafe {
                std::ffi::OsStr::from_encoded_bytes_unchecked(&path[..end])
            };
            if mkdir_p(parent, DIR_MODE) {
                Ok(())
            } else {
                Err(HookError)
            }
        }
    }
}

fn file(path: &Path) -> std::io::Result<&Path> {
    text_edit::config_path(path.as_os_str().as_encoded_bytes())
}

fn bytes<'a>(texts: &'a [&'a str]) -> Vec<&'a [u8]> {
    texts.iter().map(|text| text.as_bytes()).collect()
}

/// Write `script` at `path` with mode 0755 when the file is absent, equal
/// to `script`, or equal to one of `legacy`. Anything else is left alone
/// and reported as false.
pub fn write_owned_hook_script_path(
    path: &Path,
    script: &str,
    legacy: &[&str],
) -> bool {
    file(path)
        .and_then(|file| {
            text_edit::migrate(
                file,
                script.as_bytes(),
                &bytes(legacy),
                Some(SCRIPT_MODE),
            )
        })
        .is_ok_and(|ownership| ownership == text_edit::Ownership::Owned)
}

/// Delete `path` when its bytes are `current` or one of `released`.
#[cfg(all(test, unix))]
pub fn remove_owned_hook_script(
    path: &str,
    current: &str,
    released: &[&str],
) -> HookResult<Ownership> {
    remove_owned_hook_script_path(Path::new(path), current, released)
}

pub fn remove_owned_hook_script_path(
    path: &Path,
    current: &str,
    released: &[&str],
) -> HookResult<Ownership> {
    match file(path).and_then(|file| {
        text_edit::remove_document(file, current.as_bytes(), &bytes(released))
    }) {
        Ok(text_edit::Ownership::Owned) => Ok(Ownership::Owned),
        Ok(text_edit::Ownership::Foreign) => Ok(Ownership::Foreign),
        Err(_) => Err(HookError),
    }
}

/// Windows cleanup of the extensionless twin of a `.cmd` script. A modified
/// or foreign file at the reserved path is kept and is not an error. POSIX
/// keeps the extensionless name, so there the twin is the script itself and
/// callers skip this.
#[cfg(all(test, unix))]
pub fn remove_owned_legacy_hook_script(
    hooks_dir: &str,
    legacy_name: &str,
    current_script: &str,
    released: &[&str],
) -> HookResult {
    remove_owned_legacy_hook_script_path(
        Path::new(hooks_dir),
        legacy_name,
        current_script,
        released,
    )
}

pub fn remove_owned_legacy_hook_script_path(
    hooks_dir: &Path,
    legacy_name: &str,
    current_script: &str,
    released: &[&str],
) -> HookResult {
    let legacy_path = config_child_path(hooks_dir, legacy_name)?;
    remove_owned_hook_script_path(&legacy_path, current_script, released)
        .map(drop)
}

/// Install one Claude Code hook script under `<config dir>/hooks`.
pub fn install_claude_hook_script(
    context: &ClaudeContext<'_>,
    script: ClaudeScript,
    home: &(impl AsRef<std::path::Path> + ?Sized),
    binary_path: &str,
) -> bool {
    let install = || -> HookResult<bool> {
        let config_dir = claude_config_dir_path(context, home);
        if config_dir.as_os_str().is_empty() {
            return Ok(false);
        }
        let hooks_dir = config_child_path(&config_dir, "hooks")?;
        if !mkdir_p(hooks_dir.as_os_str(), SCRIPT_MODE as c_int) {
            return Ok(false);
        }
        let script_path = config_child_path(&hooks_dir, script.name())?;
        let text = build_current_hook_script(script, binary_path)?;
        let released = released_hook_scripts(script, binary_path);
        let released: Vec<&str> = released.iter().map(String::as_str).collect();
        if cfg!(windows) {
            remove_owned_legacy_hook_script_path(
                &hooks_dir,
                script.legacy_name(),
                &text,
                &released,
            )?;
        }
        Ok(write_owned_hook_script_path(&script_path, &text, &released))
    };
    install().unwrap_or(false)
}

/// Dry-run check: would `install_claude_hook_script` accept the file that
/// is on disk now, or refuse it because the file is not ours. It only
/// reads. An unreadable or unsafe state counts as a refusal, so the preview
/// warns instead of promising.
pub fn hook_script_write_would_succeed(
    context: &ClaudeContext<'_>,
    home: &(impl AsRef<std::path::Path> + ?Sized),
    binary_path: &str,
    script_name: &str,
) -> bool {
    let check = || -> HookResult<bool> {
        let config_dir = claude_config_dir_path(context, home);
        if config_dir.as_os_str().is_empty() {
            return Ok(false);
        }
        let script_path =
            config_child_path(&config_dir, &format!("hooks/{script_name}"))?;
        // An unknown name is checked against the gate text, as in C.
        let script = ClaudeScript::from_name(script_name);
        let text = build_current_hook_script(
            script.unwrap_or(ClaudeScript::Gate),
            binary_path,
        )?;
        // The real write accepts the released shapes, so the preview must
        // too, or it would warn about a script that upgrades fine.
        let released = script.map_or_else(Vec::new, |script| {
            released_hook_scripts(script, binary_path)
        });
        let released: Vec<&str> = released.iter().map(String::as_str).collect();
        file(&script_path)
            .and_then(|file| {
                text_edit::document_status(
                    file,
                    text.as_bytes(),
                    &bytes(&released),
                )
            })
            .map(|ownership| ownership == text_edit::Ownership::Owned)
            .map_err(|_| HookError)
    };
    check().unwrap_or(false)
}

fn install_adapter_script(
    script_path: &Path,
    script: HookResult<String>,
) -> bool {
    ensure_parent_dir(script_path).is_ok()
        && script.is_ok_and(|script| {
            write_owned_hook_script_path(script_path, &script, &[])
        })
}

pub fn install_augment_session_script(
    binary_path: &str,
    script_path: &(impl AsRef<std::path::Path> + ?Sized),
) -> bool {
    install_adapter_script(
        script_path.as_ref(),
        build_augment_session_script(binary_path),
    )
}

pub fn install_augment_coverage_script(
    binary_path: &str,
    script_path: &(impl AsRef<std::path::Path> + ?Sized),
) -> bool {
    install_adapter_script(
        script_path.as_ref(),
        build_augment_coverage_script(binary_path),
    )
}

#[cfg(all(test, unix))]
#[path = "scripts_file_test.rs"]
mod tests;
