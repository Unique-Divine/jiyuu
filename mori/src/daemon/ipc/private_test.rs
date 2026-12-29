use super::endpoint_test::endpoint;
use super::*;
use crate::{
    daemon_test::TempDir, ipc::native::cbm_daemon_ipc_listen as listen,
};
use std::{
    ffi::CString,
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt, symlink},
    path::Path,
};

fn owned(path: &Path, mode: u32) -> fs::Metadata {
    let status = path.symlink_metadata().unwrap();
    assert_eq!(status.mode() & 0o7777, mode);
    assert_eq!(status.uid(), sys::euid());
    status
}

#[test]
fn owner_only() {
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"9999aaaabbbbcccc");
    let listener = listen(Some(&ep)).unwrap();
    let runtime = Path::new(ep.runtime_dir.to_str().unwrap());
    assert!(owned(runtime, 0o700).is_dir());
    let socket = Path::new(ep.address.to_str().unwrap());
    let anchor = Path::new(ep.anchor_address.to_str().unwrap());
    let marker = socket.with_added_extension("identity");
    let a = owned(socket, 0o600);
    let b = owned(anchor, 0o600);
    assert!(a.file_type().is_socket() && b.file_type().is_socket());
    assert_eq!((a.nlink(), b.nlink()), (2, 2));
    assert_eq!((a.dev(), a.ino()), (b.dev(), b.ino()));
    let identity = owned(&marker, 0o600);
    assert!(identity.is_file());
    assert_eq!(identity.nlink(), 1);
    assert!(!socket.with_added_extension("pending").try_exists().unwrap());
    listener.close();
    for path in [socket, anchor, &marker] {
        assert!(!path.try_exists().unwrap());
    }
}

fn log(directory: &CStr, name: &CStr, limit: usize, message: &CStr) -> bool {
    let Some(stream) = private_dir::open_private_log(directory, name, limit)
    else {
        return false;
    };
    // SAFETY: the newly opened stream owns its descriptor and is closed once.
    unsafe {
        let fd = libc::fileno(stream);
        assert_ne!(libc::fcntl(fd, libc::F_GETFD) & libc::FD_CLOEXEC, 0);
        assert_ne!(libc::fcntl(fd, libc::F_GETFL) & libc::O_APPEND, 0);
        assert!(libc::fputs(message.as_ptr(), stream) >= 0);
        assert_eq!(libc::fclose(stream), 0);
    }
    true
}

#[test]
fn first_cache_tree() {
    let dir = TempDir::new();
    assert!(!dir.0.join("first").try_exists().unwrap());
    assert!(log(
        &dir.path("first/cache/logs"),
        c"daemon.log",
        4096,
        c"first startup\n"
    ));
    for path in ["first", "first/cache", "first/cache/logs"] {
        assert!(owned(&dir.0.join(path), 0o700).is_dir());
    }
    assert!(owned(&dir.0.join("first/cache/logs/daemon.log"), 0o600).is_file());
}

fn directory(path: &Path, mode: u32) {
    fs::create_dir(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn harden_cache() {
    let dir = TempDir::new();
    directory(&dir.0.join("cache"), 0o755);
    assert!(private_dir::secure_private_directory(&dir.path("cache")));
    assert!(owned(&dir.0.join("cache"), 0o700).is_dir());
}

#[test]
fn unsafe_ancestor() {
    let dir = TempDir::new();
    directory(&dir.0.join("unsafe"), 0o777);
    assert!(!private_dir::secure_private_directory(
        &dir.path("unsafe/cache")
    ));
    assert!(owned(&dir.0.join("unsafe"), 0o777).is_dir());
    assert!(!dir.0.join("unsafe/cache").try_exists().unwrap());
}

#[test]
fn symlink_log() {
    let dir = TempDir::new();
    let logs = dir.0.join("logs");
    let victim = dir.0.join("victim");
    let sentinel = dir.0.join("sentinel");
    let path = logs.join("daemon.log");
    directory(&victim, 0o700);
    fs::write(&sentinel, [0x4d]).unwrap();
    let open = || log(&dir.path("logs"), c"daemon.log", 4096, c"secure\n");
    symlink(&victim, &logs).unwrap();
    assert!(!open());
    fs::remove_file(&logs).unwrap();
    assert!(open());
    assert!(owned(&logs, 0o700).is_dir());
    assert!(owned(&path, 0o600).is_file());
    fs::remove_file(&path).unwrap();
    symlink(&sentinel, &path).unwrap();
    assert!(!open());
    assert_eq!(fs::read(sentinel).unwrap(), [0x4d]);
}

#[test]
fn unsafe_endpoints() {
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"ddddeeeeffff0000");
    let socket = Path::new(ep.address.to_str().unwrap());
    fs::write(socket, [0x42]).unwrap();
    assert!(listen(Some(&ep)).is_none());
    assert!(socket.symlink_metadata().unwrap().is_file());
    assert_eq!(fs::read(socket).unwrap(), [0x42]);
    fs::remove_file(socket).unwrap();
    let sentinel = dir.0.join("sentinel");
    fs::write(&sentinel, [0x7e]).unwrap();
    symlink(&sentinel, socket).unwrap();
    assert!(listen(Some(&ep)).is_none());
    assert!(socket.is_symlink());
    assert_eq!(fs::read(sentinel).unwrap(), [0x7e]);
}

#[test]
fn group_writable() {
    let dir = TempDir::new();
    directory(&dir.0.join("group-writable"), 0o775);
    assert!(private_dir::secure_private_directory(
        &dir.path("group-writable/cache")
    ));
    assert!(owned(&dir.0.join("group-writable/cache"), 0o700).is_dir());
}

#[test]
fn world_writable() {
    let dir = TempDir::new();
    directory(&dir.0.join("world-writable"), 0o777);
    assert!(!private_dir::secure_private_directory(
        &dir.path("world-writable/cache")
    ));
}

#[test]
fn rotation() {
    let dir = TempDir::new();
    let root = dir.path("");
    for name in [c"", c".", c"..", c"a/b", c"a\\b"] {
        assert!(!log(&root, name, 4, c""));
    }
    let name = |len| CString::new("l".repeat(len)).unwrap();
    assert!(!log(&root, &name(254), 4, c""));
    assert!(log(&root, &name(253), 4, c""));
    let path = dir.0.join("d.log");
    let previous = dir.0.join("d.log.1");
    assert!(!log(&root, c"d.log", 0, c""));
    let write = |text| log(&root, c"d.log", 4, text);
    for (text, size, old) in [
        (c"1234", 4, None),
        (c"5", 5, None),
        (c"ab", 2, Some(5)),
        (c"cde", 5, Some(5)),
        (c"f", 1, Some(5)),
    ] {
        assert!(write(text));
        assert_eq!(path.metadata().unwrap().len(), size);
        assert_eq!(previous.metadata().ok().map(|m| m.len()), old);
    }
    let alias = dir.0.join("alias");
    fs::hard_link(&path, &alias).unwrap();
    assert!(!write(c""));
    fs::remove_file(alias).unwrap();
    fs::remove_file(&previous).unwrap();
    fs::create_dir(&previous).unwrap();
    assert!(write(c"123456"));
    assert!(!write(c""));
    assert_eq!(path.metadata().unwrap().len(), 7);
}

fn detail() -> String {
    // SAFETY: the diagnostic is a terminated thread-local string.
    unsafe { CStr::from_ptr(cbm_daemon_ipc_validation_detail()) }
        .to_str()
        .unwrap()
        .to_owned()
}

#[test]
fn drvfs_hint() {
    use crate::ipc::seams::WSL_DRVFS;
    let dir = TempDir::new();
    directory(&dir.0.join("e"), 0o777);
    let cache = dir.path("e/codebase_memory_cache");
    WSL_DRVFS.set(true);
    let refused = !private_dir::secure_private_directory(&cache);
    WSL_DRVFS.set(false);
    assert!(refused);
    let why = detail();
    for s in [
        "CONTAINING 'codebase_memory_cache'",
        "/etc/wsl.conf",
        "metadata,umask=22,fmask=11",
        "wsl --shutdown",
        "(e.g. ~/.cache)",
    ] {
        assert!(why.contains(s), "{why}");
    }
    assert!(!private_dir::secure_private_directory(&cache));
    let plain = detail();
    assert!(plain.contains("CONTAINING 'codebase_memory_cache'"));
    assert!(!plain.contains("wsl.conf"));
}

fn foreign(uid: u32, depth: usize) -> String {
    use crate::ipc::seams;
    let dir = TempDir::new();
    let base = format!("{}shared-fs", "level-component-24-chars/".repeat(depth));
    fs::create_dir_all(dir.0.join(&base)).unwrap();
    let shared = dir.path(&base);
    if depth > 0 {
        assert!(shared.as_bytes().len() > 384);
    }
    let cache = dir.path(&format!("{base}/cache"));
    seams::FOREIGN_OWNER
        .set(Some((sys::file_id(&sys::lstat(&shared).unwrap()), uid)));
    let refused = !private_dir::secure_private_directory(&cache);
    seams::FOREIGN_OWNER.set(None);
    let why = detail();
    assert!(refused);
    assert!(!dir.0.join(base).join("cache").try_exists().unwrap());
    assert!(private_dir::secure_private_directory(&cache));
    why
}

fn owner(uid: u32) -> Option<String> {
    let mut buf = [0; 16384];
    let mut entry = std::mem::MaybeUninit::uninit();
    let mut out = ptr::null_mut();
    // SAFETY: getpwuid_r borrows both buffers until the name is copied.
    unsafe {
        assert_eq!(
            libc::getpwuid_r(
                uid,
                entry.as_mut_ptr(),
                buf.as_mut_ptr(),
                buf.len(),
                &mut out
            ),
            0
        );
        let name = out.as_ref()?.pw_name;
        if name.is_null() {
            return None;
        }
        let name = CStr::from_ptr(name).to_str().unwrap();
        (!name.is_empty()).then(|| name.to_owned())
    }
}

#[test]
fn foreign_ancestor() {
    let uid = sys::euid() + 4242;
    assert!(owner(uid).is_none());
    let why = foreign(uid, 0);
    assert!(
        why.contains("/shared-fs'")
            && why.contains(&format!("owned by uid {uid},"))
    );
    assert!(why.contains("CBM_CACHE_DIR") && !why.contains("errno"));
}

#[test]
fn named_owner() {
    let Some(name) = owner(1) else { return };
    let why = foreign(1, 0);
    assert!(why.contains(&format!("owned by uid 1 ({name}),")));
    assert!(why.contains("/shared-fs'"));
}

#[test]
fn long_path_remedy() {
    let why = foreign(1, 16);
    assert!(why.len() < 384 && why.starts_with("'..."));
    assert!(why.contains("/shared-fs' is owned by uid 1"));
    assert!(why.ends_with("Use a location whose parent directories are yours or root's (e.g. set CBM_CACHE_DIR)"));
}

#[test]
fn single_uid_map() {
    for map in ["1000 1000 1\n", "1000 0 1"] {
        assert!(private_dir::is_single_uid_map(map.as_bytes(), 1000));
    }
    for map in [
        "0 0 4294967295\n",
        "1000 1000 2\n",
        "42 1000 1\n",
        "1000 1000 1\n0 0 1\n",
        "",
        "not a map",
    ] {
        assert!(!private_dir::is_single_uid_map(map.as_bytes(), 1000));
    }
}

#[test]
fn overflow_policy() {
    let overflow = 65534;
    let ok = |uid, mode, on: bool| {
        private_dir::is_trusted_ancestor(uid, mode, 1000, on.then_some(overflow))
    };
    for mode in [0o755, 0o700, 0o1777] {
        assert!(ok(overflow, mode, true));
    }
    for mode in [0o777, 0o775] {
        assert!(!ok(overflow, mode, true));
    }
    for mode in [0o755, 0o1777] {
        assert!(!ok(overflow, mode, false));
    }
    assert!(ok(1000, 0o755, true));
    assert!(ok(1000, 0o700, false));
    assert!(ok(0, 0o1777, true));
    assert!(!ok(0, 0o777, true));
    assert!(!ok(4242, 0o755, true));
}

#[cfg(target_os = "linux")]
#[test]
fn overflow_recomputed() {
    use crate::ipc::seams;
    let dir = TempDir::new();
    let path = dir.path("x");
    let count = || seams::OVERFLOW_READS.get();
    for _ in 0..2 {
        let before = count();
        private_dir::secure_private_directory(&path);
        assert!(count() > before);
    }
}

#[test]
fn refusal_text() {
    let dir = TempDir::new();
    let refuse = |path: &CStr| {
        assert!(!private_dir::secure_private_directory(path));
        detail()
    };
    assert_eq!(refuse(c"/"), "/: no path components resolved");
    let error = |path: &CStr, errno| {
        assert_eq!(
            refuse(path),
            format!(
                "{}: ancestry component validation failed (errno {errno})",
                path.to_str().unwrap()
            )
        )
    };
    error(c"", 0);
    error(&dir.path(".."), libc::EEXIST);
    fs::write(dir.0.join("file"), [0x31]).unwrap();
    error(&dir.path("file"), libc::ENOTDIR);
    if sys::euid() != 0 {
        directory(&dir.0.join("locked"), 0o500);
        error(&dir.path("locked/new"), libc::EACCES);
        fs::remove_dir(dir.0.join("locked")).unwrap();
    }
    directory(&dir.0.join("open"), 0o777);
    let child = dir.path("open/child");
    assert_eq!(
        refuse(&child),
        format!(
            "{}: the directory CONTAINING 'child' is not a usable private-directory parent (it must be owned by you, not world-writable, and carry no allow-ACL). Check that containing directory, not 'child' itself",
            child.to_str().unwrap()
        )
    );
    assert!(!dir.0.join("open/child").try_exists().unwrap());
    let name = "n".repeat(239);
    let long = dir.path(&format!("open/{name}"));
    let expected = format!(
        "{}: the directory CONTAINING '{name}' is not a usable private-directory parent",
        long.to_str().unwrap()
    );
    assert_eq!(refuse(&long).as_bytes(), &expected.as_bytes()[..383]);
    let path = CString::new(format!("{}//./open//", dir.0.display())).unwrap();
    assert!(private_dir::secure_private_directory(&path));
    assert_eq!(detail(), "");
    assert!(owned(&dir.0.join("open"), 0o700).is_dir());
}

#[test]
fn socket_length() {
    let dir = TempDir::new();
    let full = dir.0.canonicalize().unwrap();
    let fixed = format!("/cbm-daemon-{}/cbm-0a1b2c3d4e5f6074.sock", sys::euid());
    // SAFETY: a zeroed socket address consists entirely of integers.
    let address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let limit = address.sun_path.len();
    for length in [limit - 1, limit] {
        let fill = length - fixed.len() - full.as_os_str().len() - 1;
        let child = full.join("p".repeat(fill));
        directory(&child, 0o700);
        let path = CString::new(child.as_os_str().as_encoded_bytes()).unwrap();
        let ep = Endpoint::new(c"0a1b2c3d4e5f6074", Some(&path));
        assert_eq!(ep.is_some(), length < limit);
        if let Some(ep) = ep {
            assert_eq!(ep.address.as_bytes().len(), length);
        }
    }
}

#[test]
fn socket_links() {
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"0a1b2c3d4e5f6075");
    let runtime = Path::new(ep.runtime_dir.to_str().unwrap());
    let socket = Path::new(ep.address.to_str().unwrap());
    let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
    let legacy = || cbm_daemon_ipc_legacy_generation_probe(Some(&ep));
    for mode in [0o600, 0o644, 0o660, 0o700, 0o400] {
        fs::set_permissions(socket, fs::Permissions::from_mode(mode)).unwrap();
        assert_eq!(Connection::connect(&ep, 1000).is_some(), mode == 0o600);
        assert_eq!(legacy(), if mode == 0o600 { 1 } else { -1 });
    }
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600)).unwrap();
    fs::hard_link(socket, runtime.join("second")).unwrap();
    drop(Connection::connect(&ep, 1000).unwrap());
    fs::hard_link(socket, runtime.join("third")).unwrap();
    assert!(Connection::connect(&ep, 1000).is_none());
    for name in ["second", "third"] {
        fs::remove_file(runtime.join(name)).unwrap();
    }
    drop(listener);
    for round in 0..2 {
        let start = std::time::Instant::now();
        assert!(Connection::connect(&ep, 60).is_none());
        assert!(start.elapsed().as_millis() >= 50);
        assert!(Connection::connect(&ep, 0).is_none());
        if round == 0 {
            fs::remove_file(socket).unwrap();
        }
    }
    fs::set_permissions(runtime, fs::Permissions::from_mode(0o750)).unwrap();
    assert!(Connection::connect(&ep, 1000).is_none());
    assert_eq!(legacy(), -1);
    assert!(LifetimeReservation::probe(&ep).is_err());
    assert!(StartupLock::try_acquire(&ep).is_err());
    fs::set_permissions(runtime, fs::Permissions::from_mode(0o700)).unwrap();
    drop(StartupLock::try_acquire(&ep).unwrap().unwrap());
}
