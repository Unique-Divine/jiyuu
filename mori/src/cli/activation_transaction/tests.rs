//! The removal transaction against real directories. Each test names the C
//! case it was converted from. Where a C case staged a replacement, the test
//! stages a removal, which runs the same directory checks.

use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "mori-activation-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        private_dir(&path);
        Self(fs::canonicalize(path).unwrap())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn private_dir(path: &Path) {
    fs::create_dir(path).unwrap();
    #[cfg(unix)]
    chmod(path, 0o700);
}

#[cfg(unix)]
fn chmod(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn stage(target: &Path) -> Result<Transaction, Status> {
    let target = CString::new(target.to_str().unwrap()).unwrap();
    Transaction::stage_removal(&target)
}

fn refused(target: &Path) {
    assert_eq!(stage(target).err(), Some(Status::Io), "{target:?}");
}

fn backup_path(transaction: &Transaction) -> PathBuf {
    let backup = transaction.backup.as_ref().unwrap();
    PathBuf::from(backup.entry.path.to_str().unwrap())
}

fn names(directory: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

// C: activation_transaction_removal_can_rollback_or_finalize
// The C case restored through the rollback call. Close runs the same restore.
#[test]
fn removal_restores_on_close_or_finalizes() {
    let fixture = Fixture::new();
    let target = fixture.path("cbm");
    fs::write(&target, "old").unwrap();

    let mut transaction = stage(&target).unwrap();
    assert_eq!(transaction.commit(), Ok(()));
    assert!(!target.exists());
    assert_eq!(transaction.close(), Ok(()));
    assert_eq!(fs::read_to_string(&target).unwrap(), "old");
    assert_eq!(names(&fixture.0), ["cbm"]);

    let mut transaction = stage(&target).unwrap();
    let backup = backup_path(&transaction);
    assert!(backup.starts_with(&fixture.0));
    assert_eq!(transaction.commit(), Ok(()));
    assert_eq!(fs::read_to_string(&backup).unwrap(), "old");
    assert_eq!(transaction.finalize(), Ok(Status::Ok));
    assert!(transaction.deferred_path().is_none());
    assert!(!target.exists());
    assert!(!backup.exists());
    assert_eq!(transaction.close(), Ok(()));
    assert!(names(&fixture.0).is_empty());
}

// C: activation_transaction_rejects_cross_account_writable_target_directory
#[cfg(unix)]
#[test]
fn rejects_cross_account_writable_target_directory() {
    let fixture = Fixture::new();
    chmod(&fixture.0, 0o777);
    refused(&fixture.path("cbm"));
    chmod(&fixture.0, 0o700);
}

// C: activation_transaction_permission_refusal_names_directory_and_mode
#[cfg(unix)]
#[test]
fn permission_refusal_names_directory_and_mode() {
    let fixture = Fixture::new();
    // A group-writable ancestor is admitted. The directory itself is not.
    chmod(&fixture.0, 0o775);
    refused(&fixture.path("cbm"));
    let note = refusal_note();
    chmod(&fixture.0, 0o700);
    assert!(
        note.contains("install_dir_group_or_world_writable"),
        "{note}"
    );
    assert!(note.contains("0775"), "{note}");
    assert!(note.contains(fixture.0.to_str().unwrap()), "{note}");
}

#[cfg(unix)]
mod log {
    use std::ffi::{CStr, c_char, c_int};
    use std::sync::Mutex;

    const WARN: c_int = 2;
    const TEXT: c_int = 0;
    const TEE: c_int = 1;

    unsafe extern "C" {
        fn cbm_log_get_level() -> c_int;
        fn cbm_log_set_level(level: c_int);
        fn cbm_log_get_format() -> c_int;
        fn cbm_log_set_format(format: c_int);
        fn cbm_log_set_sink(sink: Option<unsafe extern "C" fn(*const c_char)>);
        fn cbm_log_set_sink_ex(
            sink: Option<unsafe extern "C" fn(*const c_char)>,
            mode: c_int,
        );
    }

    static WARNINGS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    unsafe extern "C" fn capture(line: *const c_char) {
        // SAFETY: the logger passes a NUL-terminated line.
        let line = unsafe { CStr::from_ptr(line) }.to_string_lossy();
        if line.contains("msg=activation.ancestor_group_writable ") {
            WARNINGS.lock().unwrap().push(line.into_owned());
        }
    }

    /// The ancestor warnings the C logger writes while `run` runs.
    pub(super) fn ancestor_warnings(run: impl FnOnce()) -> Vec<String> {
        // SAFETY: the logger calls take plain values and a static function.
        let (level, format) = unsafe {
            let saved = (cbm_log_get_level(), cbm_log_get_format());
            cbm_log_set_level(WARN);
            cbm_log_set_format(TEXT);
            cbm_log_set_sink_ex(Some(capture), TEE);
            saved
        };
        run();
        // SAFETY: as above.
        unsafe {
            cbm_log_set_sink(None);
            cbm_log_set_format(format);
            cbm_log_set_level(level);
        }
        std::mem::take(&mut *WARNINGS.lock().unwrap())
    }
}

// C: activation_transaction_admits_group_writable_ancestor
#[cfg(unix)]
#[test]
fn admits_group_writable_ancestor() {
    let parent = Fixture::new();
    let child = parent.path("bin");
    private_dir(&child);
    chmod(&parent.0, 0o775);

    let mut staged = None;
    let warnings =
        log::ancestor_warnings(|| staged = Some(stage(&child.join("cbm"))));
    chmod(&parent.0, 0o700);
    let mut transaction = staged.unwrap().unwrap();
    assert_eq!(transaction.close(), Ok(()));
    let expected = format!(" path={} mode=0775", parent.0.display());
    assert!(
        warnings.iter().any(|line| line.contains(&expected)),
        "{warnings:?}"
    );
}

// C: activation_transaction_refuses_world_writable_ancestor
#[cfg(unix)]
#[test]
fn refuses_world_writable_ancestor() {
    let parent = Fixture::new();
    let child = parent.path("bin");
    private_dir(&child);
    chmod(&parent.0, 0o777);
    refused(&child.join("cbm"));
    let note = refusal_note();
    chmod(&parent.0, 0o700);
    assert!(
        note.contains("ancestor_directory_world_writable (mode 0777,"),
        "{note}"
    );
    let (_, location) = note.split_once(" at ").unwrap();
    assert_eq!(Path::new(location), parent.0);
}

// C: activation_transaction_rejects_symlink_candidate_target_and_parent
// The candidate half of the C case staged a replacement file.
#[cfg(unix)]
#[test]
fn rejects_symlink_target_and_parent() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    let installed = fixture.path("installed");
    fs::write(&installed, "installed").unwrap();
    symlink(&installed, fixture.path("target-link")).unwrap();
    let real_parent = fixture.path("real-parent");
    private_dir(&real_parent);
    private_dir(&real_parent.join("nested"));
    fs::write(real_parent.join("cbm"), "old").unwrap();
    fs::write(real_parent.join("nested/cbm"), "old").unwrap();
    symlink(&real_parent, fixture.path("parent-link")).unwrap();

    refused(&fixture.path("target-link"));
    refused(&fixture.path("parent-link/cbm"));
    refused(&fixture.path("parent-link/nested/cbm"));
    assert_eq!(fs::read_to_string(&installed).unwrap(), "installed");
    assert_eq!(names(&real_parent), ["cbm", "nested"]);
    assert_eq!(names(&real_parent.join("nested")), ["cbm"]);
}

#[cfg(unix)]
fn c(path: &Path) -> CString {
    CString::new(path.to_str().unwrap()).unwrap()
}

#[cfg(unix)]
fn uid() -> libc::uid_t {
    // SAFETY: geteuid takes no arguments.
    unsafe { libc::geteuid() }
}

// Only the owner of the link is substituted. Resolving and inspecting the
// target use the file system, so the tests need no chown.
#[cfg(unix)]
fn alias() -> (Fixture, CString, CString) {
    let fixture = Fixture::new();
    private_dir(&fixture.path("target"));
    std::os::unix::fs::symlink(fixture.path("target"), fixture.path("alias"))
        .unwrap();
    let link = c(&fixture.path("alias"));
    let mapped = c(&fixture.path("target/bin/cbm"));
    (fixture, link, mapped)
}

// C: activation_transaction_alias_rejects_untrusted_link_owner
#[cfg(unix)]
#[test]
fn alias_rejects_untrusted_link_owner() {
    let (_fixture, link, mapped) = alias();
    let own = uid();
    let other = if own == 0 { 1 } else { 0 };
    assert_eq!(
        platform::map_alias(&link, own, own, false, b"/bin/cbm").unwrap(),
        mapped
    );
    assert!(platform::map_alias(&link, other, own, false, b"/bin/cbm").is_err());
}

// C: activation_transaction_alias_allows_own_target_only_when_enabled
#[cfg(unix)]
#[test]
fn alias_allows_own_target_only_when_enabled() {
    let (_fixture, link, mapped) = alias();
    let trusted = if uid() == 0 { 1 } else { 0 };
    assert!(
        platform::map_alias(&link, trusted, trusted, false, b"/bin/cbm")
            .is_err()
    );
    assert_eq!(
        platform::map_alias(&link, trusted, trusted, true, b"/bin/cbm").unwrap(),
        mapped
    );
}

// C: activation_transaction_follows_trusted_per_user_home_entry
// Managed Linux hosts keep /home a real directory and point the per-user
// entry elsewhere. The seam stands a fixture tree in for /home and the test
// account in for root.
#[cfg(target_os = "linux")]
#[test]
fn follows_trusted_per_user_home_entry() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            refusal::set_home_root_for_test(None);
        }
    }

    let fixture = Fixture::new();
    let home = fixture.path("home");
    fs::create_dir(&home).unwrap();
    chmod(&home, 0o755);
    let relocated = fixture.path("local-alice");
    private_dir(&relocated);
    private_dir(&relocated.join("bin"));
    let installed = relocated.join("bin/cbm");
    fs::write(&installed, "old").unwrap();
    std::os::unix::fs::symlink(&relocated, home.join("alice")).unwrap();
    let target = home.join("alice/bin/cbm");

    // Without the seam the entry is an ordinary user symlink.
    refused(&target);
    let _reset = Reset;
    // A home root that belongs to another owner is refused.
    refusal::set_home_root_for_test(Some((c(&home), uid() + 1)));
    refused(&target);
    // A home root others can write could have its entry swapped.
    refusal::set_home_root_for_test(Some((c(&home), uid())));
    chmod(&home, 0o775);
    refused(&target);
    chmod(&home, 0o755);

    let mut transaction = stage(&target).unwrap();
    assert_eq!(transaction.commit(), Ok(()));
    assert_eq!(transaction.finalize(), Ok(Status::Ok));
    assert_eq!(transaction.close(), Ok(()));
    assert!(!installed.exists());
    assert!(names(&relocated.join("bin")).is_empty());
}

// C: activation_transaction_fails_closed_if_target_directory_is_replaced
#[test]
fn fails_closed_if_target_directory_is_replaced() {
    let fixture = Fixture::new();
    let active = fixture.path("active");
    let moved = fixture.path("moved");
    private_dir(&active);
    fs::write(active.join("cbm"), "old").unwrap();

    let mut transaction = stage(&active.join("cbm")).unwrap();
    fs::rename(&active, &moved).unwrap();
    private_dir(&active);
    assert_eq!(transaction.commit(), Err(Status::Io));
    assert_eq!(fs::read_to_string(moved.join("cbm")).unwrap(), "old");
    assert!(names(&active).is_empty());
    fs::remove_dir(&active).unwrap();
    fs::rename(&moved, &active).unwrap();
    assert_eq!(transaction.close(), Ok(()));
    assert_eq!(names(&active), ["cbm"]);
}

// C: activation_transaction_close_keeps_recoverable_backup_on_conflict
#[test]
fn close_keeps_recoverable_backup_on_conflict() {
    let fixture = Fixture::new();
    let target = fixture.path("mori");
    fs::write(&target, "old").unwrap();

    let mut transaction = stage(&target).unwrap();
    let backup = backup_path(&transaction);
    assert_eq!(transaction.commit(), Ok(()));
    fs::write(&target, "winner").unwrap();
    assert_eq!(transaction.close(), Err(Status::RollbackFailed));
    assert_eq!(fs::read_to_string(&target).unwrap(), "winner");
    assert_eq!(fs::read_to_string(&backup).unwrap(), "old");

    fs::remove_file(&target).unwrap();
    assert_eq!(transaction.close(), Ok(()));
    assert_eq!(fs::read_to_string(&target).unwrap(), "old");
    assert_eq!(names(&fixture.0), ["mori"]);
}

// C: activation_transaction_removal_survives_transient_rename_locks
// Retiring a running Windows image is a rename, and that rename can lose to
// a handle that is about to go away. The retry must absorb such a failure.
#[cfg(windows)]
#[test]
fn removal_survives_transient_rename_locks() {
    let fixture = Fixture::new();
    let target = fixture.path("cbm");
    fs::write(&target, "old").unwrap();

    let mut transaction = stage(&target).unwrap();
    platform::rename_failures(3);
    let committed = transaction.commit();
    platform::rename_failures(0);
    assert_eq!(committed, Ok(()));
    assert!(!target.exists());
    assert_eq!(transaction.finalize(), Ok(Status::Ok));
    assert_eq!(transaction.close(), Ok(()));

    // Past the retry budget the commit fails and leaves the target in place.
    fs::write(&target, "old").unwrap();
    let mut transaction = stage(&target).unwrap();
    platform::rename_failures(64);
    let committed = transaction.commit();
    platform::rename_failures(0);
    assert_eq!(committed, Err(Status::Io));
    assert!(target.exists());
    assert_eq!(transaction.close(), Ok(()));
}
