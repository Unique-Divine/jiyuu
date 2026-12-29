//! Classify process roles from platform argv.

use std::ffi::{CStr, OsString, c_char, c_int};

use crate::args::{self, Parsed};

// Keep these discriminants in sync with cbm_daemon_process_role_t in
// daemon/bootstrap.h.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) enum ProcessRole {
    Invalid = 0,
    Stateless = 1,
    Daemon = 2,
    Worker = 3,
    McpClient = 4,
    LocalCli = 5,
    HookClient = 6,
    DaemonCtl = 7,
}

/// Borrow the original C strings, including non-UTF-8 bytes on POSIX.
///
/// # Safety
/// When argv is non-null, it must address argc slots that outlive the iterator.
/// Each slot must be null or point to a valid NUL-terminated string.
pub unsafe fn argv_bytes<'a>(
    argc: c_int,
    argv: *const *mut c_char,
) -> impl Iterator<Item = &'a [u8]> + Clone {
    let argv = if argc > 0 && !argv.is_null() {
        // SAFETY: the caller guarantees argc initialized slots.
        unsafe { std::slice::from_raw_parts(argv, argc as usize) }
    } else {
        &[]
    };
    argv.iter().map(|&arg| {
        if arg.is_null() {
            return b"".as_slice();
        }
        // SAFETY: Each non-null entry is a valid NUL-terminated string.
        unsafe { CStr::from_ptr(arg) }.to_bytes()
    })
}

fn positive_worker_budget(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .try_fold(0usize, |value, &byte| {
            if byte.is_ascii_digit() {
                value.checked_mul(10)?.checked_add(usize::from(byte - b'0'))
            } else {
                None
            }
        })
        .is_some_and(|value| value > 0)
}

// Syntactic gate for the supervisor's re-exec. C verifies the actual build
// identity and worker options again before admitting the worker.
fn worker_args_exact<'a>(mut args: impl Iterator<Item = &'a [u8]>) -> bool {
    let [
        Some(b"cli"),
        Some(b"--index-worker"),
        Some(b"--index-worker-build"),
        Some(fingerprint),
        Some(b"index_repository"),
        Some(payload),
        Some(b"--response-out"),
        Some(response),
    ] = std::array::from_fn(|_| args.next())
    else {
        return false;
    };
    if fingerprint.len() != 64
        || !fingerprint
            .iter()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        || payload.is_empty()
        || response.is_empty()
    {
        return false;
    }

    let mut flags = args.peekable();
    if flags
        .next_if_eq(&b"--index-worker-memory-budget-bytes".as_slice())
        .is_some()
        && !flags.next().is_some_and(positive_worker_budget)
    {
        return false;
    }
    flags.next_if_eq(&b"--index-worker-single-thread".as_slice());
    for option in [
        b"--index-worker-marker".as_slice(),
        b"--index-worker-quarantine",
        b"--index-worker-publish-fence",
    ] {
        if flags.next_if_eq(&option).is_some()
            && !flags.next().is_some_and(|value| !value.is_empty())
        {
            return false;
        }
    }
    flags.next().is_none()
}

/// The role of an internal process or a hook, which clap never parses:
/// the daemon and the index worker have exact argument lists, and a hook
/// must not pay for building the command tree.
pub(crate) fn reserved_role<'a>(
    mut args: impl Iterator<Item = &'a [u8]> + Clone,
) -> Option<ProcessRole> {
    if args.next().is_none_or(<[u8]>::is_empty) {
        return Some(ProcessRole::Invalid);
    }

    const DAEMON_INTERNAL: &[u8] = b"--cbm-daemon-internal";
    if args.clone().any(|arg| arg == DAEMON_INTERNAL) {
        let exact = args.next() == Some(DAEMON_INTERNAL)
            && matches!(
                (args.next(), args.next()),
                (None, None) | (Some(b"--cbm-daemon-permanent"), None)
            );
        return Some(if exact {
            ProcessRole::Daemon
        } else {
            ProcessRole::Invalid
        });
    }
    if args.clone().any(|arg| arg == b"--index-worker") {
        return Some(if worker_args_exact(args) {
            ProcessRole::Worker
        } else {
            ProcessRole::Invalid
        });
    }
    hook_index(args).map(|_| ProcessRole::HookClient)
}

/// Skip global options before the hook without interpreting tool arguments.
pub(crate) fn hook_index<'a>(
    args: impl Iterator<Item = &'a [u8]>,
) -> Option<usize> {
    let mut args = args.enumerate();
    while let Some((index, arg)) = args.next() {
        match arg {
            b"--profile" => (),
            b"--home" => {
                args.next()?;
            }
            b"hook-augment" => return Some(index + 1),
            _ if arg.starts_with(b"--home=") => (),
            _ => return None,
        }
    }
    None
}

/// The role that runs a parsed command. Help anywhere in a `cli` call is
/// stateless, so tool help never waits for the daemon.
pub(crate) fn command_role(command: &Parsed) -> ProcessRole {
    match command {
        Parsed::Serve { .. } => ProcessRole::McpClient,
        Parsed::Cli(args)
            if args.iter().any(|arg| arg == "--help" || arg == "-h") =>
        {
            ProcessRole::Stateless
        }
        Parsed::Cli(_) | Parsed::Config(_) => ProcessRole::LocalCli,
        Parsed::Daemon { .. } => ProcessRole::DaemonCtl,
        _ => ProcessRole::Stateless,
    }
}

/// Process arguments as clap takes them. Windows argv is UTF-8 here.
pub fn os_args<'a>(args: impl Iterator<Item = &'a [u8]>) -> Vec<OsString> {
    args.map(|arg| {
        #[cfg(unix)]
        return <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(
            arg,
        )
        .to_owned();
        #[cfg(not(unix))]
        return String::from_utf8_lossy(arg).into_owned().into();
    })
    .collect()
}

fn process_role<'a>(
    args: impl Iterator<Item = &'a [u8]> + Clone,
) -> ProcessRole {
    if let Some(role) = reserved_role(args.clone()) {
        return role;
    }
    // Help, `--version` and usage errors print and exit without a daemon.
    match args::parse(args::command("", None, None), os_args(args)) {
        Ok(invocation) => command_role(&invocation.command),
        Err(_) => ProcessRole::Stateless,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_process_role(
    argc: c_int,
    argv: *const *mut c_char,
) -> ProcessRole {
    // SAFETY: C passes a live argv vector or NULL.
    process_role(unsafe { argv_bytes(argc, argv) })
}

#[cfg(test)]
mod tests {
    use super::ProcessRole::*;
    use super::process_role;

    #[test]
    fn roles_follow_the_internal_arguments_and_the_parsed_command() {
        const BUILD: &[u8] =
            b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let cases: &[(&[&[u8]], _)] = &[
            (&[], Invalid),
            (&[b"mori"], McpClient),
            (&[b"mori", b"--ui=true", b"--port=9750"], McpClient),
            (&[b"mori", b"--bogus"], McpClient),
            (&[b"mori", b"--version"], Stateless),
            (&[b"mori", b"--profile", b"--help"], Stateless),
            (&[b"mori", b"instal"], Stateless),
            (&[b"mori", b"install", b"--dry-run"], Stateless),
            (&[b"mori", b"update", b"-n"], Stateless),
            (&[b"mori", b"config", b"list"], LocalCli),
            (&[b"mori", b"config", b"--help"], Stateless),
            (&[b"mori", b"cli", b"search_graph", b"{}"], LocalCli),
            (&[b"mori", b"cli", b"search_graph", b"--help"], Stateless),
            // Tool arguments cannot name another command.
            (&[b"mori", b"cli", b"t", b"--query", b"--version"], LocalCli),
            (&[b"mori", b"cli", b"t", b"daemon", b"start"], LocalCli),
            (&[b"mori", b"daemon", b"status"], DaemonCtl),
            (&[b"mori", b"daemon", b"--help"], Stateless),
            (&[b"mori", b"hook-augment"], HookClient),
            (&[b"mori", b"hook-augment", b"--help"], HookClient),
            (&[b"mori", b"--profile", b"hook-augment"], HookClient),
            (&[b"mori", b"--cbm-daemon-internal"], Daemon),
            (&[b"mori", b"--cbm-daemon-internal", b"cli"], Invalid),
            (&[b"mori", b"--help", b"--index-worker"], Invalid),
            (
                &[b"mori", b"cli", b"t", b"--query", b"--index-worker"],
                Invalid,
            ),
            (
                &[
                    b"mori",
                    b"cli",
                    b"--index-worker",
                    b"--index-worker-build",
                    BUILD,
                    b"index_repository",
                    b"{}",
                    b"--response-out",
                    b"/tmp/response",
                ],
                Worker,
            ),
        ];
        for (args, expected) in cases {
            assert_eq!(
                process_role(args.iter().copied()) as u8,
                *expected as u8,
                "{args:?}"
            );
        }
    }
}

#[cfg(all(unix, test, feature = "c-backend"))]
#[path = "bootstrap_role_test.rs"]
mod bootstrap_role_test;
