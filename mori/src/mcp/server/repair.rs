//! Publish a verified snapshot before removing a corrupt live generation.
//! The caller holds the project mutation guard throughout this operation.
use super::*;
use std::fs::{self, OpenOptions};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_now_ns() -> u64;
    fn cbm_store_backup_path(source: Text, target: Text) -> i32;
    fn cbm_store_prepare_path_for_replace(path: Text) -> i32;
    fn cbm_remove_db_sidecars(path: Text) -> i32;
    fn cbm_unlink(path: Text) -> i32;
}

fn os(path: &CStr) -> Option<&Path> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(Path::new(std::ffi::OsStr::from_bytes(path.to_bytes())))
    }
    #[cfg(windows)]
    {
        Some(Path::new(path.to_str().ok()?))
    }
}

struct Pending(CString);
impl Drop for Pending {
    fn drop(&mut self) {
        // SAFETY: Only remove the exclusively reserved staging name and its sidecars.
        unsafe {
            cbm_remove_db_sidecars(c_str(&self.0));
            cbm_unlink(c_str(&self.0));
        }
    }
}

fn reserve(path: &CStr) -> Option<(Pending, CString)> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    for _ in 0..128 {
        // SAFETY: The monotonic clock requires no arguments.
        let token = unsafe { cbm_now_ns() }
            ^ (u64::from(std::process::id()) << 32)
            ^ SEQUENCE.fetch_add(1, Relaxed);
        let name = |suffix: &str| {
            CString::new([path.to_bytes(), suffix.as_bytes()].concat()).ok()
        };
        let backup = name(&format!(".corrupt.{token:016x}"))?;
        let pending = name(&format!(".corrupt.pending.{token:016x}"))?;
        if pending.count_bytes() >= 2048 {
            return None;
        }
        if os(&backup)?.exists() {
            continue;
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(os(&pending)?) {
            Ok(_) => return Some((Pending(pending), backup)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

#[cfg(unix)]
fn publish(pending: &Path, backup: &Path) -> bool {
    if fs::hard_link(pending, backup).is_err() {
        return false;
    }
    let sync = || {
        let dir = fs::File::open(backup.parent().unwrap_or(Path::new(".")))?;
        loop {
            match dir.sync_all() {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                    continue;
                }
                result => return result,
            }
        }
    };
    if sync().is_err() {
        let _ = fs::remove_file(backup);
        return false;
    }
    let _ = fs::remove_file(pending);
    let _ = sync();
    true
}
#[cfg(windows)]
fn publish(pending: &Path, backup: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(old: *const u16, new: *const u16, flags: u32) -> i32;
    }
    let wide =
        |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    // SAFETY: Both paths are terminated. WRITE_THROUGH does not replace an existing backup.
    unsafe { MoveFileExW(wide(pending).as_ptr(), wide(backup).as_ptr(), 8) != 0 }
}

fn snapshot(server: &Server, path: &CStr) -> Result<CString, &'static CStr> {
    let (pending, backup) =
        reserve(path).ok_or(c"cannot reserve unique backup")?;
    // SAFETY: The store borrows terminated paths and writes only our pending file.
    if unsafe {
        cbm_store_backup_path(c_str(path), c_str(&pending.0)) != 0
            || cbm_store_prepare_path_for_replace(c_str(&pending.0)) != 0
    } {
        return Err(c"cannot create self-contained recovery snapshot");
    }
    drop(
        crate::projects::catalog::Store::open(&pending.0)
            .ok_or(c"recovery snapshot cannot be reopened")?,
    );
    if !allowed(server, c"before_snapshot_publish")
        || !os(&pending.0)
            .zip(os(&backup))
            .is_some_and(|(p, b)| publish(p, b))
    {
        return Err(c"cannot atomically publish recovery snapshot");
    }
    Ok(backup)
}
fn allowed(s: &Server, step: &CStr) -> bool {
    let (callback, context) = s.hooks.quarantine;
    // SAFETY: The registered test hook borrows the step for this call.
    callback.is_none_or(|f| unsafe { f(context, c_str(step)) })
}

pub(super) fn quarantine(server: &Server, project: &CStr, path: &CStr) {
    let result = snapshot(server, path);
    let mut removed = false;
    // SAFETY: Log fields borrow terminated strings and every variadic list ends with NULL.
    unsafe {
        let report = |event: &CStr, reason: &CStr| {
            cbm_log(
                3,
                c_str(event),
                c_str(c"project"),
                c_str(project),
                c_str(c"path"),
                c_str(path),
                c_str(c"reason"),
                c_str(reason),
                null::<c_char>(),
            )
        };
        match &result {
            Err(reason) => report(c"store.auto_clean_failed", reason),
            Ok(backup) => {
                let failure = if !allowed(server, c"after_snapshot_publish") {
                    Some(c"backup complete; live generation retained")
                } else if os(path).is_none_or(|p| {
                    fs::remove_file(p)
                        .is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound)
                }) {
                    Some(c"backup complete; live database removal failed")
                } else {
                    None
                };
                if let Some(reason) = failure {
                    cbm_log(
                        3,
                        c_str(c"store.auto_clean_failed"),
                        c_str(c"project"),
                        c_str(project),
                        c_str(c"path"),
                        c_str(path),
                        c_str(c"reason"),
                        c_str(reason),
                        c_str(c"backup"),
                        c_str(backup),
                        null::<c_char>(),
                    );
                } else {
                    removed = true;
                    if cbm_remove_db_sidecars(c_str(path)) != 0 {
                        report(
                            c"store.auto_clean_sidecars",
                            c"backup complete; stale sidecar cleanup deferred",
                        );
                    }
                }
            }
        }
        let backup = if removed {
            result.as_deref().unwrap_or(c"none")
        } else {
            c"none"
        };
        cbm_log(
            3,
            c_str(c"store.auto_clean"),
            c_str(c"project"),
            c_str(project),
            c_str(c"path"),
            c_str(path),
            c_str(c"action"),
            c_str(if removed {
                c"corrupt generation quarantined"
            } else {
                c"corrupt generation preserved"
            }),
            c_str(c"backup"),
            c_str(backup),
            null::<c_char>(),
        );
    }
}
