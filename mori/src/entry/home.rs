//! Select storage while startup is single-threaded, before loading settings.

use crate::args::{DaemonAction, Invocation, Parsed, Uninstall};
use std::ffi::{CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::{env, fs, io};

fn hook_home<'a>(
    mut args: impl Iterator<Item = &'a [u8]>,
) -> io::Result<Option<&'a OsStr>> {
    let mut home = None;
    while let Some(arg) = args.next() {
        let value = match arg {
            b"--event" | b"--dialect" => {
                args.next();
                continue;
            }
            b"--home" => args.next().unwrap_or_default(),
            _ => match arg.strip_prefix(b"--home=") {
                Some(value) => value,
                None => continue,
            },
        };
        if home.replace(OsStr::from_bytes(value)).is_some() {
            return Err(io::Error::other("use --home only once"));
        }
    }
    Ok(home)
}

pub(super) fn prepare<'a>(
    invocation: Option<&Invocation>,
    args: impl Iterator<Item = &'a [u8]>,
) -> io::Result<()> {
    let command = invocation.map(|v| &v.command);
    let dry_run = matches!(
        command,
        Some(
            Parsed::Install { dry_run: true }
                | Parsed::Update { dry_run: true }
                | Parsed::Uninstall(Uninstall { dry_run: true, .. })
        )
    );
    let home = match invocation {
        Some(command) => command.home.as_deref(),
        None => hook_home(args.skip(1))?,
    };
    if let Some(home) = home {
        if home.is_empty() {
            return Err(io::Error::other("--home requires a nonempty DIR"));
        }
        let cache = std::path::absolute(home)?;
        let runtime = cache.join("runtime");
        if runtime.as_os_str().len() >= 4096 {
            return Err(io::Error::other(
                "path too long. Use a shorter --home DIR",
            ));
        }
        if !dry_run {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&runtime)?;
        }
        // SAFETY: process entry precedes threads and all cache consumers.
        unsafe {
            env::set_var("CBM_CACHE_DIR", cache);
            env::set_var("CBM_RUNTIME_DIR", runtime);
        }
        return Ok(());
    }
    if dry_run
        || ["CBM_CACHE_DIR", "CBM_RUNTIME_DIR"]
            .iter()
            .any(|key| env::var_os(key).is_some_and(|v| !v.is_empty()))
    {
        return Ok(());
    }
    migrate(command)
}

fn migrate(command: Option<&Parsed>) -> io::Result<()> {
    // SAFETY: borrow the native thread-local result until the next resolution.
    let cache = unsafe { super::process::cbm_resolve_cache_dir() };
    if cache.is_null() {
        return Ok(());
    }
    // SAFETY: a non-null resolver result is NUL-terminated.
    let cache = Path::new(OsStr::from_bytes(
        unsafe { CStr::from_ptr(cache) }.to_bytes(),
    ));
    let old = cache.with_file_name("codebase-memory-mcp");
    if cache.try_exists()? || cache.is_symlink() || !old.try_exists()? {
        return Ok(());
    }
    // Lock the parent so the lock survives a rename without a marker file.
    let parent = fs::File::open(cache.parent().unwrap())?;
    parent.lock()?;
    if cache.try_exists()? || cache.is_symlink() || !old.try_exists()? {
        return Ok(());
    }
    if matches!(
        command,
        Some(Parsed::Daemon {
            action: DaemonAction::Stop,
            ..
        })
    ) {
        // SAFETY: as above. Stop must still identify the old cache.
        unsafe { env::set_var("CBM_CACHE_DIR", old) };
        return Ok(());
    }
    if !old.metadata()?.is_dir() {
        return Err(io::Error::other(
            "~/.cache/codebase-memory-mcp is not a directory",
        ));
    }
    let _startup = crate::ipc::idle_default_endpoint().ok_or_else(|| {
        io::Error::other(
            "cannot move ~/.cache/codebase-memory-mcp while the daemon may be active. \
             Run `mori daemon stop`, then retry.",
        )
    })?;
    fs::rename(old, cache)
}
