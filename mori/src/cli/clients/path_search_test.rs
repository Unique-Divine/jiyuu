use super::*;
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "mori-cli-search-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn executable(&self, relative: &str) -> PathBuf {
        let file = self.0.join(relative);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "fixture\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        file
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cli_find_cli_not_found() {
    let fixture = Fixture::new();
    assert!(
        in_path(
            b"nonexistent-binary-xyz",
            fixture.path().as_os_str().as_bytes()
        )
        .is_none()
    );
}

#[test]
fn cli_find_cli_fallback_paths() {
    let fixture = Fixture::new();
    let name = "mori-test-cli-search-b-199";
    let home = fixture.path().to_str().unwrap();
    for location in [".cargo/bin", ".local/bin", ".npm/bin"] {
        let file = fixture.executable(&format!("{location}/{name}"));
        assert_eq!(find_cli(name, home).as_deref(), file.to_str());
    }
}

#[test]
fn cli_find_cli_long_path_beyond_four_kb_issue221() {
    let fixture = Fixture::new();
    let file = fixture.executable("fakecli");
    let mut path = vec![b'x'; 5000];
    path.push(b':');
    path.extend_from_slice(fixture.path().as_os_str().as_bytes());
    assert_eq!(
        in_path(b"fakecli", &path).as_deref(),
        Some(file.as_os_str().as_bytes())
    );
}

#[test]
fn cli_find_cli_result_is_thread_local() {
    let fixture = Fixture::new();
    let first = fixture.executable(".npm/bin/mori-test-first-b199");
    let second = fixture.executable(".npm/bin/mori-test-second-b199");
    let home = CString::new(fixture.path().as_os_str().as_bytes()).unwrap();
    let other_home = home.clone();
    // SAFETY: the static name and home are terminated C strings.
    let retained =
        unsafe { cbm_find_cli(c"mori-test-first-b199".as_ptr(), home.as_ptr()) };
    std::thread::spawn(move || {
        // SAFETY: the static name and home are terminated C strings.
        let found = unsafe {
            cbm_find_cli(c"mori-test-second-b199".as_ptr(), other_home.as_ptr())
        };
        // SAFETY: find_cli returns a terminated thread-local string.
        assert_eq!(
            unsafe { CStr::from_ptr(found) }.to_bytes(),
            second.as_os_str().as_bytes()
        );
    })
    .join()
    .unwrap();
    // SAFETY: the first thread's buffer is still live.
    assert_eq!(
        unsafe { CStr::from_ptr(retained) }.to_bytes(),
        first.as_os_str().as_bytes()
    );
}
