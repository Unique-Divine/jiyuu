//! `mori uninstall`: remove what older codebase-memory-mcp installs wrote.

use std::ffi::{CStr, CString, c_char};
use std::io::{IsTerminal, Read, Write};

use super::activation::activate;
use super::args::{self, Uninstall};
use super::engine::{Engine, cache_dir, home_path, normalize_path_sep, say};
use super::indexes;
use super::prompt::Prompt;
use super::transaction::native::{Removal, fail_stop, log_deferred};
use super::transaction::{
    Hooks, abort, abort_or_fail_stop, commit_removal,
    finalize_committed_or_fail_stop,
};
use crate::clients::{DetectedAgents, detect_agents};

/// `CBM_DAEMON_RUNTIME_ACTIVATION_UNINSTALL`.
const ACTIVATION_UNINSTALL: i32 = 3;
/// `CLI_ACTIVATION_PARTIAL`.
const PARTIAL: i32 = 2;

const HELP: &str = "Usage: mori uninstall [options]\n\n\
Removes what older codebase-memory-mcp installs wrote: the binary in\n\
~/.local/bin and its agent configurations. The mori-graph entries that\n\
`mori install` writes stay; remove them with `claude mcp remove mori-graph`\n\
and `codex mcp remove mori-graph`.\n\
THIS IS DESTRUCTIVE. Project indexes are kept by default. An interactive\n\
terminal is asked separately; the default answer is to keep them.\n\n\
Options:\n\
\x20 --dry-run          Show what would be removed, change nothing\n\
\x20 --dir=PATH         Uninstall from a custom install directory\n\
\x20 --delete-indexes   Also delete every project index (overrides --no)\n\
\x20 -y, --yes          Do not prompt; indexes are kept unless explicitly deleted\n\
\x20 -n, --no           Decline prompts; --delete-indexes still takes precedence\n\
\x20 -h, --help         Show this help and exit\n\n\
Run with --dry-run first if you are unsure.\n";

unsafe extern "C" {
    fn cbm_cli_get_version() -> *const c_char;
}

/// The directory part of the binary path, as the C split it.
fn parent_dir(bin_path: &str) -> Option<&str> {
    let separators: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    match bin_path.rfind(separators) {
        None | Some(0) => None,
        Some(slash) => Some(&bin_path[..slash]),
    }
}

/// `cli_uninstall_report_leftover_installer`: name the updater script next
/// to the binary. Uninstall cannot prove it owns that file, so it stays.
fn report_leftover_installer(
    out: &mut dyn Write,
    bin_path: &str,
    dry_run: bool,
) {
    let Some(dir) = parent_dir(bin_path) else {
        return;
    };
    let names: &[&str] = if cfg!(windows) {
        &["install.ps1", "install.sh"]
    } else {
        &["install.sh"]
    };
    for name in names {
        let installer_path = format!("{dir}/{name}");
        if installer_path.len() >= 1024
            || std::fs::metadata(&installer_path).is_err()
        {
            continue;
        }
        if dry_run {
            let _ = writeln!(
                out,
                "Would leave {installer_path} in place (remove it yourself if you want it gone)."
            );
        } else {
            let _ = write!(
                out,
                "\nLeft in place: {installer_path}\n  \
                 This is the updater; uninstall does not delete it because it cannot\n  \
                 prove it owns it. To remove it as well:\n\n    rm \"{installer_path}\"\n"
            );
        }
    }
}

struct Activation<'a> {
    home: &'a str,
    bin_path: &'a str,
    agents: DetectedAgents,
    binary_exists: bool,
    delete_indexes: bool,
    dry_run: bool,
}

/// `cli_uninstall_activate`: every filesystem change of an uninstall. It
/// runs inside the activation guard, so no daemon generation starts or runs
/// on a partly removed installation.
fn uninstall_activate(
    engine: &mut Engine<'_>,
    activation: &Activation<'_>,
    transaction: &mut Option<Removal>,
) -> i32 {
    let Activation {
        home,
        bin_path,
        dry_run,
        ..
    } = *activation;
    engine.uninstall_agent_configs(&activation.agents, home, bin_path, dry_run);

    #[cfg(windows)]
    if let Some(bin_dir) = parent_dir(bin_path).filter(|dir| dir.len() < 1024) {
        use super::windows_path::{Removal as PathRemoval, remove_user_path};
        match remove_user_path(bin_dir.as_bytes(), dry_run) {
            PathRemoval::Removed => {
                if dry_run {
                    say!(
                        engine,
                        "\nWould remove {bin_dir} from the current-user PATH"
                    );
                } else {
                    say!(
                        engine,
                        "\nRemoved {bin_dir} from the current-user PATH"
                    );
                }
            }
            PathRemoval::Failed => {
                let _ = writeln!(
                    engine.err,
                    "warning: could not update the current-user PATH; {bin_dir} may remain on it"
                );
            }
            PathRemoval::Absent => {}
        }
    }

    if activation.delete_indexes && !dry_run {
        let cache = cache_dir();
        let cache = cache.as_deref();
        let expected = indexes::count(cache);
        let removed = indexes::remove(cache);
        say!(engine, "Removed {removed} index(es).");
        if removed != expected {
            abort_or_fail_stop(
                transaction,
                "uninstall_transaction_index_failure_abort",
                fail_stop,
            );
            let _ = writeln!(
                engine.err,
                "error: only {removed} of {expected} indexes could be removed"
            );
            return PARTIAL;
        }
    }
    if !dry_run && transaction.is_some() {
        if !commit_removal(transaction.as_mut()) {
            abort_or_fail_stop(
                transaction,
                "uninstall_transaction_removal_recovery",
                fail_stop,
            );
            let _ = writeln!(
                engine.err,
                "error: failed to remove {bin_path}; completed configuration/index cleanup may remain"
            );
            return PARTIAL;
        }
        finalize_committed_or_fail_stop(
            transaction,
            "uninstall_transaction_removal_finalize",
            &mut Hooks {
                err: &mut *engine.err,
                log_deferred,
                fail_stop,
            },
        );
    }
    if activation.binary_exists {
        if dry_run {
            say!(engine, "Would remove {bin_path}");
        } else {
            say!(engine, "Removed {bin_path}");
        }
    }
    report_leftover_installer(engine.out, bin_path, dry_run);
    0
}

/// `cbm_cmd_uninstall`.
pub(super) fn uninstall(
    args: &[&[u8]],
    input: &mut impl Read,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let (dry_run, delete_requested, requested_bin_dir) =
        match args::uninstall(args) {
            Uninstall::Help => {
                let _ = out.write_all(HELP.as_bytes());
                return 0;
            }
            Uninstall::MissingDirectory => {
                let _ = writeln!(err, "error: --dir requires a non-empty path");
                return 1;
            }
            Uninstall::Unknown(arg) => {
                let _ = err.write_all(b"error: unknown uninstall option: ");
                let _ = err.write_all(arg);
                let _ = err.write_all(b"\n");
                return 1;
            }
            Uninstall::Run {
                dry_run,
                delete_indexes,
                bin_dir,
            } => (dry_run, delete_indexes, bin_dir),
        };
    let mut prompt = Prompt::default();
    prompt.parse(args);

    let Some(home) = home_path() else {
        let _ =
            writeln!(err, "error: HOME not set (use USERPROFILE on Windows)");
        return 1;
    };
    // shortcut: the engine builds every client path from home as text, so
    // a home that is not UTF-8 stops here. Upgrade when Engine takes a Path.
    let Ok(home) = home.into_os_string().into_string() else {
        let _ = writeln!(
            err,
            "error: HOME is not valid UTF-8; mori uninstall cannot use it"
        );
        return 1;
    };
    let _ = writeln!(out, "mori uninstall\n");

    let agents = detect_agents(&home);
    let terminal = std::io::stdin().is_terminal();
    let cache = cache_dir();
    let delete_indexes = {
        let mut asked_err = Vec::new();
        let decided = indexes::decide_uninstall(
            cache.as_deref(),
            delete_requested,
            dry_run,
            prompt.interactive() && terminal,
            &mut &mut *out,
            |question, mut out| {
                prompt.ask(question, terminal, input, &mut out, &mut asked_err)
            },
        );
        let _ = err.write_all(&asked_err);
        decided
    };

    let leaf = if cfg!(windows) {
        "codebase-memory-mcp.exe"
    } else {
        "codebase-memory-mcp"
    };
    let bin_path = match requested_bin_dir {
        Some(dir) => match std::str::from_utf8(dir) {
            Ok(dir) => format!("{dir}/{leaf}"),
            Err(_) => {
                let _ = writeln!(err, "error: --dir is not valid UTF-8");
                return 1;
            }
        },
        None => format!("{home}/.local/bin/{leaf}"),
    };
    if bin_path.len() >= 1024 {
        let _ = writeln!(err, "error: uninstall target path is too long");
        return 1;
    }
    let bin_path = normalize_path_sep(bin_path);
    let binary_exists = std::fs::symlink_metadata(&bin_path).is_ok();
    let mut transaction = None;
    if !dry_run && binary_exists {
        let staged = CString::new(bin_path.as_str())
            .map_err(|_| "invalid argument".to_owned())
            .and_then(|path| Removal::stage(&path));
        match staged {
            Ok(removal) => transaction = Some(removal),
            Err(message) => {
                let _ = writeln!(
                    err,
                    "error: failed to stage uninstall transaction: {message}"
                );
                return 1;
            }
        }
    }
    let activation = Activation {
        home: &home,
        bin_path: &bin_path,
        agents,
        binary_exists,
        delete_indexes,
        dry_run,
    };
    let mut engine = Engine::new(out, err);
    let status = if dry_run {
        uninstall_activate(&mut engine, &activation, &mut transaction)
    } else {
        // SAFETY: the getter returns the static version string main set.
        let version = unsafe { CStr::from_ptr(cbm_cli_get_version()) };
        activate(
            ACTIVATION_UNINSTALL,
            version,
            ("", ""),
            true,
            None,
            false,
            || uninstall_activate(&mut engine, &activation, &mut transaction),
        )
    };
    let _ = abort(&mut transaction);
    if status != 0 {
        return 1;
    }
    if engine.uninstall_errors != 0 {
        engine.failures_report(dry_run);
        engine.failures_reset();
        say!(
            engine,
            "\nUninstall finished with errors; the files listed above still hold \
             codebase-memory-mcp entries. Please restart your coding-agent sessions \
             to properly take this into account."
        );
        if dry_run {
            say!(engine, "(dry-run — no files were modified)");
        }
        return 1;
    }
    say!(
        engine,
        "\nUninstall complete. Please restart your coding-agent sessions \
         to properly take this into account."
    );
    if dry_run {
        say!(engine, "(dry-run — no files were modified)");
    }
    0
}

#[cfg(test)]
#[path = "uninstall_test.rs"]
mod tests;
