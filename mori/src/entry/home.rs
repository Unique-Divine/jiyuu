//! Select storage while startup is single-threaded, before loading settings.

use crate::args::{Invocation, Parsed, Uninstall};
use std::ffi::{CStr, CString, OsStr};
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
    if !dry_run && env::var_os("CBM_CACHE_DIR").is_none_or(|v| v.is_empty()) {
        select_default(invocation.is_none())?;
    }
    Ok(())
}

fn select_default(hook: bool) -> io::Result<()> {
    // SAFETY: the native thread-local path is NUL-terminated when present.
    let cache = unsafe { super::process::cbm_resolve_cache_dir() };
    if cache.is_null() {
        return Ok(());
    }
    // SAFETY: copy before another call can reuse the resolver buffer.
    let cache = Path::new(OsStr::from_bytes(
        unsafe { CStr::from_ptr(cache) }.to_bytes(),
    ))
    .to_owned();
    let old = cache.with_file_name("codebase-memory-mcp");
    if !old.try_exists()? {
        return Ok(());
    }
    if cache.try_exists()? || cache.is_symlink() {
        if !hook && no_projects(&cache) {
            eprintln!(
                "mori: ~/.cache/mori has no projects. Leaving ~/.cache/codebase-memory-mcp untouched."
            );
        }
        return Ok(());
    }
    if !hook {
        match migrate(&old, &cache) {
            Ok(()) => return Ok(()),
            Err(reason) => eprintln!(
                "mori: using ~/.cache/codebase-memory-mcp because it could not move to ~/.cache/mori: {reason}"
            ),
        }
    }
    // SAFETY: startup is still single-threaded. Children inherit the same cache.
    unsafe { env::set_var("CBM_CACHE_DIR", old) };
    Ok(())
}

fn no_projects(cache: &Path) -> bool {
    unsafe extern "C" {
        fn cbm_is_project_index_db(name: *const std::ffi::c_char) -> bool;
    }
    fs::read_dir(cache).is_ok_and(|mut entries| {
        entries.all(|entry| {
            let Ok(entry) = entry else { return false };
            let name = CString::new(entry.file_name().as_bytes()).unwrap();
            // The activity journal also ends in .db.
            // SAFETY: name is a live C string.
            name.as_c_str() == c"activity.db"
                || !unsafe { cbm_is_project_index_db(name.as_ptr()) }
        })
    })
}

fn migrate(old: &Path, cache: &Path) -> io::Result<()> {
    // Lock the parent so the lock survives a rename without a marker file.
    let parent = fs::File::open(cache.parent().unwrap())?;
    parent.lock()?;
    if cache.try_exists()? || cache.is_symlink() || !old.try_exists()? {
        return Ok(());
    }
    if !old.metadata()?.is_dir() {
        return Err(io::Error::other("source is not a directory"));
    }
    let runtime = env::var_os("CBM_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(|value| CString::new(value.as_bytes()))
        .transpose()?;
    let _startup = crate::ipc::idle_endpoints(runtime.as_deref()).ok_or_else(|| {
        io::Error::other("a daemon may be active. Close sessions and run `mori daemon stop` before retrying.")
    })?;
    #[cfg(target_os = "linux")]
    if in_use(&old.canonicalize()?)? {
        return Err(io::Error::other("another process has files open there"));
    }
    fs::rename(old, cache)
}

#[cfg(target_os = "linux")]
fn in_use(old: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    // A daemon may be using a runtime parent this process knows nothing about.
    // SAFETY: geteuid reads the calling process's effective uid.
    let uid = unsafe { libc::geteuid() };
    for process in fs::read_dir("/proc")?.flatten() {
        if !process
            .file_name()
            .as_bytes()
            .iter()
            .all(u8::is_ascii_digit)
            || !process.metadata().is_ok_and(|meta| meta.uid() == uid)
        {
            continue;
        }
        let Ok(files) = fs::read_dir(process.path().join("fd")) else {
            continue;
        };
        if files.flatten().any(|fd| {
            fs::read_link(fd.path()).is_ok_and(|path| path.starts_with(old))
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}
