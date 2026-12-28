//! Darwin's extended ACLs can grant mutation rights independently of mode bits.
use super::endpoint_test::endpoint;
use super::*;
use crate::daemon_test::TempDir;
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    process::Command,
};

fn install(path: &Path, deny_inherited: bool) -> bool {
    // SAFETY: getegid has no preconditions. Use group 0 or 1, whichever
    // differs from the caller's effective group.
    let group = if unsafe { libc::getegid() } == 0 {
        "daemon"
    } else {
        "wheel"
    };
    let rights = if deny_inherited {
        "deny add_file,add_subdirectory,delete_child,file_inherit,directory_inherit"
    } else {
        "allow add_file,add_subdirectory,delete_child"
    };
    let out = Command::new("/bin/chmod")
        .env("LC_ALL", "C")
        .arg("+a")
        .arg(format!("group:{group} {rights}"))
        .arg(path)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() && err.contains("Operation not supported") {
        return false;
    }
    assert!(out.status.success(), "{err}");
    true
}

fn entries(path: &Path) -> usize {
    let out = Command::new("/bin/ls")
        .arg("-lde")
        .arg(path)
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .skip(1)
        .count()
}

fn runtime(ep: &Endpoint) -> PathBuf {
    PathBuf::from(ep.runtime_dir.to_str().unwrap())
}
fn private(path: &Path) {
    let m = path.symlink_metadata().unwrap();
    assert!(m.is_dir());
    assert_eq!(m.mode() & 0o777, 0o700);
}

#[test]
fn inherited_deny() {
    let dir = TempDir::new();
    if !install(&dir.0, true) {
        return;
    }
    private(&dir.0);
    let control = dir.0.join("inheritance-control");
    fs::DirBuilder::new().mode(0o700).create(&control).unwrap();
    private(&control);
    assert!(entries(&control) > 0);
    fs::remove_dir(control).unwrap();
    let ep = endpoint(&dir, c"aa11bb22cc33dd44");
    private(&runtime(&ep));
    assert_eq!(entries(&runtime(&ep)), 0);
}

#[test]
fn unsafe_ancestor() {
    let dir = TempDir::new();
    if !install(&dir.0, false) {
        return;
    }
    let snapshot = || {
        let m = dir.0.symlink_metadata().unwrap();
        (m.dev(), m.ino(), m.mode() & 0o7777, entries(&dir.0))
    };
    let before = snapshot();
    assert!(before.3 > 0);
    assert!(Endpoint::new(c"bb22cc33dd44ee55", Some(&dir.path(""))).is_none());
    assert_eq!(before, snapshot());
    assert_eq!(dir.0.read_dir().unwrap().count(), 0);
}

#[test]
fn existing_runtime() {
    let dir = TempDir::new();
    let key = c"ee55aa66bb77cc88";
    let path = runtime(&endpoint(&dir, key));
    if !install(&path, false) {
        return;
    }
    private(&path);
    assert!(entries(&path) > 0);
    if let Some(ep) = Endpoint::new(key, Some(&dir.path(""))) {
        if let Ok(lock) = StartupLock::try_acquire(&ep) {
            assert!(lock.is_some());
            assert_eq!(entries(&path), 0);
        }
    }
}

#[test]
fn invalidate_endpoint() {
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"aa77bb88cc99dd00");
    if !install(&runtime(&ep), false) {
        return;
    }
    private(&runtime(&ep));
    assert!(StartupLock::try_acquire(&ep).is_err());
}

#[test]
fn invalidate_startup() {
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"ee11dd22cc33bb44");
    let mut lock = StartupLock::try_acquire(&ep).unwrap().unwrap();
    let path = runtime(&ep).join("cbm-ee11dd22cc33bb44.startup-v2.lock");
    if !install(&path, false) {
        return;
    }
    let m = path.symlink_metadata().unwrap();
    assert!(m.is_file());
    assert_eq!(m.mode() & 0o7777, 0o600);
    assert!(!lock.prepare_handoff());
}
