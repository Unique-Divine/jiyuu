//! Private directories and files: who may own a path, and what is refused.

use std::ffi::{CStr, CString, c_int};
use std::io::Write as _;
use std::os::fd::{AsRawFd, IntoRawFd, OwnedFd};

use super::diagnostics::{VALIDATION_MAX, has_validation, set_validation};
use super::sys::{self, Level};

const DIRECTORY_FLAGS: c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW;
const PROBE_FLAGS: c_int = libc::O_RDONLY | libc::O_NONBLOCK;

/// The longest file name on Linux and macOS.
const NAME_MAX: usize = 255;

const WSL_DRVFS_REMEDY: &str = "WSL DrvFs mount: set /etc/wsl.conf \
    [automount] options = \"metadata,umask=22,fmask=11\", then run \
    `wsl --shutdown`; or keep the cache on the Linux filesystem \
    (e.g. ~/.cache)";

/// Checks that `path` still names `fd`, a directory only this user can use.
pub(super) fn private_directory(
    fd: &OwnedFd,
    path: &CStr,
) -> Option<libc::stat> {
    let by_handle = sys::fstat(fd)?;
    let by_path = sys::lstat(path)?;
    let private = |status: &libc::stat| {
        sys::is_kind(status, libc::S_IFDIR)
            && status.st_uid == sys::euid()
            && sys::mode_bits(status) == 0o700
    };
    (private(&by_handle)
        && private(&by_path)
        && sys::file_id(&by_handle) == sys::file_id(&by_path)
        && sys::acl_is_empty(fd))
    .then_some(by_handle)
}

/// Checks that `name` still names `fd`, a regular file only this user can
/// use, with exactly `links` names.
pub(super) fn private_file(
    directory: &OwnedFd,
    name: &CStr,
    fd: &OwnedFd,
    links: libc::nlink_t,
) -> Option<libc::stat> {
    let by_handle = sys::fstat(fd)?;
    let by_path = sys::stat_at(directory, name)?;
    (is_private_file(&by_handle, links)
        && is_private_file(&by_path, links)
        && sys::file_id(&by_handle) == sys::file_id(&by_path)
        && sys::acl_is_empty(directory)
        && sys::acl_is_empty(fd))
    .then_some(by_handle)
}

pub(super) fn is_private_file(
    status: &libc::stat,
    links: libc::nlink_t,
) -> bool {
    sys::is_kind(status, libc::S_IFREG)
        && status.st_uid == sys::euid()
        && status.st_nlink == links
        && sys::mode_bits(status) == 0o600
}

/// Opens an existing entry for inspection. A FIFO or device cannot block it.
pub(super) fn open_probe(directory: &OwnedFd, name: &CStr) -> Option<OwnedFd> {
    sys::open_at(directory, name, PROBE_FLAGS)
}

/// [`private_file`] for an entry that is not open yet.
pub(super) fn private_file_at(
    directory: &OwnedFd,
    name: &CStr,
    links: libc::nlink_t,
) -> Option<libc::stat> {
    let fd = open_probe(directory, name)?;
    let status = private_file(directory, name, &fd, links);
    if sys::close(fd) { status } else { None }
}

// Single-uid user-namespace ancestors (#1830).
//
// Inside a 1:1 user namespace (`podman --userns=keep-id`, `unshare -U
// --map-current-user`), ancestors whose real owner is unmapped, such as the
// root-owned / and /tmp, appear owned by the kernel overflow uid. Refusing
// them made the daemon unusable there.
//
// The overflow owner is accepted for ancestors only, and only when
// /proc/self/uid_map maps exactly one id, our euid. Every unmapped host uid
// shows as the overflow uid, so this does not prove "created by root". It
// does prove that nobody inside the namespace can change such an ancestor.
// A hostile host-side owner can deny service or control the socket path but
// cannot reach the private directory, which must be owned by euid. A map with
// more than one uid is refused. There is no environment variable to widen
// this.

/// True only for one mapping line `<inside> <outside> 1` with `inside` euid.
#[cfg(any(
    target_os = "linux",
    feature = "native-engine-test-seams",
    all(test, feature = "c-backend")
))]
pub(super) fn is_single_uid_map(map: &[u8], euid: libc::uid_t) -> bool {
    let fields: Vec<_> = map
        .split(u8::is_ascii_whitespace)
        .filter(|field| !field.is_empty())
        .map(decimal)
        .collect();
    matches!(fields[..], [Some(inside), Some(_), Some(1)] if inside == u64::from(euid))
}

#[cfg(any(
    target_os = "linux",
    feature = "native-engine-test-seams",
    all(test, feature = "c-backend")
))]
fn decimal(text: &[u8]) -> Option<u64> {
    std::str::from_utf8(text).ok()?.parse().ok()
}

/// The overflow uid to accept for ancestors, if any.
///
/// Read again on every call. `unshare` rewrites /proc/self/uid_map and a
/// forked child would inherit a cached answer, so a cache here would base a
/// security decision on a stale map.
fn ancestor_overflow_uid() -> Option<libc::uid_t> {
    #[cfg(any(
        feature = "native-engine-test-seams",
        all(test, feature = "c-backend")
    ))]
    if let Some(overridden) = super::seams::ancestor_overflow_uid() {
        return overridden;
    }
    #[cfg(target_os = "linux")]
    {
        let map = std::fs::read("/proc/self/uid_map").ok()?;
        if !is_single_uid_map(&map, sys::euid()) {
            return None;
        }
        // No fallback to the conventional 65534 when this is unreadable.
        let overflow = std::fs::read("/proc/sys/kernel/overflowuid").ok()?;
        decimal(overflow.trim_ascii())?.try_into().ok()
    }
    #[cfg(not(target_os = "linux"))]
    None
}

fn is_trusted_owner(
    owner: libc::uid_t,
    euid: libc::uid_t,
    overflow: Option<libc::uid_t>,
) -> bool {
    owner == 0 || owner == euid || Some(owner) == overflow
}

/// The ancestor policy over an owner and mode.
pub(super) fn is_trusted_ancestor(
    owner: libc::uid_t,
    mode: libc::mode_t,
    euid: libc::uid_t,
    overflow: Option<libc::uid_t>,
) -> bool {
    if !is_trusted_owner(owner, euid, overflow) {
        return false;
    }
    let owned_by_overflow =
        Some(owner) == overflow && owner != euid && owner != 0;
    if mode & 0o002 != 0 {
        // Any local user could swap a path component, unless this is the
        // root-owned sticky pattern such as /tmp.
        return (owner == 0 || owned_by_overflow) && mode & 0o1000 != 0;
    }
    // Group-writable ancestors are ordinary (WSL2 and some distributions ship
    // a 0775 home, #1537). An unmapped owner's group is unknown, so refuse.
    mode & 0o020 == 0 || !owned_by_overflow
}

fn is_secure_parent(directory: &OwnedFd) -> bool {
    let Some(status) = sys::fstat(directory) else {
        return false;
    };
    if !sys::is_kind(&status, libc::S_IFDIR)
        || !sys::acl_is_deny_only(directory)
        || !is_trusted_ancestor(
            status.st_uid,
            status.st_mode,
            sys::euid(),
            ancestor_overflow_uid(),
        )
    {
        return false;
    }
    if status.st_mode & 0o022 == 0o020 {
        let mode = format!("{:04o}", sys::mode_bits(&status));
        sys::log(
            Level::Warn,
            c"daemon.private_dir_group_writable_ancestor",
            &[(c"mode", &CString::new(mode).unwrap_or_default())],
        );
    }
    true
}

fn observed_owner(status: &libc::stat) -> libc::uid_t {
    #[cfg(any(
        feature = "native-engine-test-seams",
        all(test, feature = "c-backend")
    ))]
    if let Some(owner) = super::seams::foreign_owner(sys::file_id(status)) {
        return owner;
    }
    status.st_uid
}

/// The account name of `uid`, cut to 32 bytes, or empty.
///
/// Linux reads /etc/passwd. The release binary links glibc statically, where
/// getpwuid loads the host's NSS modules and can crash on a version mismatch.
/// That would hit the sssd and LDAP hosts this message is for (#1717). An
/// account from a directory service is shown by uid only.
fn owner_name(uid: libc::uid_t) -> Vec<u8> {
    const SHOWN: usize = 32;
    #[cfg(target_os = "linux")]
    let mut name = std::fs::read("/etc/passwd")
        .unwrap_or_default()
        .split(|&byte| byte == b'\n')
        .find_map(|line| {
            let mut fields = line.split(|&byte| byte == b':');
            let (name, _password, id) =
                (fields.next()?, fields.next()?, fields.next()?);
            // A line that ends at the uid is malformed.
            fields.next()?;
            (!name.is_empty() && decimal(id) == Some(uid.into()))
                .then(|| name.to_vec())
        })
        .unwrap_or_default();
    #[cfg(not(target_os = "linux"))]
    let mut name = {
        let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut found = std::ptr::null_mut();
        let mut storage = [0; 1024];
        // SAFETY: every output is writable for the lengths given. On success
        // `found` is null or points at the entry, whose strings live in
        // `storage`.
        unsafe {
            if libc::getpwuid_r(
                uid,
                entry.as_mut_ptr(),
                storage.as_mut_ptr(),
                storage.len(),
                &mut found,
            ) == 0
                && !found.is_null()
                && !(*found).pw_name.is_null()
            {
                CStr::from_ptr((*found).pw_name).to_bytes().to_vec()
            } else {
                Vec::new()
            }
        }
    };
    name.truncate(SHOWN);
    name
}

/// Names the ancestor that another account controls. The remedy must survive
/// the cut at [`VALIDATION_MAX`], so a long path loses its start instead.
fn refuse_foreign_owner(child_path: &[u8], owner: libc::uid_t) {
    let mut tail = format!("' is owned by uid {owner}").into_bytes();
    let name = owner_name(owner);
    if !name.is_empty() {
        tail.extend_from_slice(b" (");
        tail.extend_from_slice(&name);
        tail.push(b')');
    }
    let _ = write!(
        tail,
        ", not by you (uid {}) or root; that account controls this path. Use \
         a location whose parent directories are yours or root's (e.g. set \
         CBM_CACHE_DIR)",
        sys::euid()
    );
    let room = VALIDATION_MAX.saturating_sub(tail.len() + 1);
    let mut text = b"'".to_vec();
    if child_path.len() > room {
        text.extend_from_slice(b"...");
        let kept = room.saturating_sub(3);
        text.extend_from_slice(&child_path[child_path.len() - kept..]);
    } else {
        text.extend_from_slice(child_path);
    }
    text.extend_from_slice(&tail);
    set_validation(&text);
}

/// Checks one step of the walk through the two open directories. Ancestors
/// are observed, never changed.
fn is_secure_step(parent: &OwnedFd, child: &OwnedFd, child_path: &[u8]) -> bool {
    let trusted =
        |owner| is_trusted_owner(owner, sys::euid(), ancestor_overflow_uid());
    if !is_secure_parent(parent) {
        return false;
    }
    let (Some(parent), Some(child)) = (sys::fstat(parent), sys::fstat(child))
    else {
        return false;
    };
    if !sys::is_kind(&parent, libc::S_IFDIR)
        || !sys::is_kind(&child, libc::S_IFDIR)
        || !trusted(observed_owner(&parent))
    {
        return false;
    }
    let owner = observed_owner(&child);
    if !trusted(owner) {
        // An account that owns an ancestor can replace everything below it
        // after this walk (#1717).
        refuse_foreign_owner(child_path, owner);
        return false;
    }
    true
}

/// WSL2 mounts Windows drives as DrvFs over 9p. Without the `metadata` mount
/// option it reports 0777 for every directory and ignores chmod, so the
/// refusal is right. This only lets the text name the remedy (#1687).
fn is_wsl_drvfs(directory: &OwnedFd) -> bool {
    #[cfg(any(
        feature = "native-engine-test-seams",
        all(test, feature = "c-backend")
    ))]
    if super::seams::wsl_drvfs_forced() {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        const V9FS_MAGIC: u64 = 0x0102_1997;
        // Plain 9p mounts elsewhere, such as QEMU's, keep the general text.
        sys::filesystem_magic_of(directory) == Some(V9FS_MAGIC)
            && std::fs::read_to_string("/proc/sys/kernel/osrelease").is_ok_and(
                |release| {
                    ["microsoft", "Microsoft", "WSL"]
                        .iter()
                        .any(|mark| release.contains(mark))
                },
            )
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = directory;
        false
    }
}

/// Records `path: text`.
fn refuse(path: &CStr, text: std::fmt::Arguments<'_>) {
    let mut detail = path.to_bytes().to_vec();
    let _ = write!(detail, ": {text}");
    set_validation(&detail);
}

/// Names the containing directory, which is the one that was refused, and not
/// the entry inside it (#1537, #1621).
fn refuse_parent(path: &CStr, parent: &OwnedFd, component: &[u8]) {
    let mut detail = path.to_bytes().to_vec();
    detail.extend_from_slice(b": the directory CONTAINING '");
    detail.extend_from_slice(component);
    if is_wsl_drvfs(parent) {
        detail.extend_from_slice(b"' is not private (DrvFs reports 0777). ");
        detail.extend_from_slice(WSL_DRVFS_REMEDY.as_bytes());
    } else {
        detail.extend_from_slice(
            b"' is not a usable private-directory parent (it must be owned \
              by you, not world-writable, and carry no allow-ACL). Check \
              that containing directory, not '",
        );
        detail.extend_from_slice(component);
        detail.extend_from_slice(b"' itself");
    }
    set_validation(&detail);
}

/// Resolves only macOS's root-owned top-level aliases /tmp and /var before
/// the walk. Resolving the whole path would follow a symlink someone else
/// planted in it.
fn walk_path(path: &CStr) -> Option<Vec<u8>> {
    let bytes = path.to_bytes();
    #[cfg(target_os = "macos")]
    for alias in [c"/tmp", c"/var"] {
        let Some(rest) = bytes.strip_prefix(alias.to_bytes()) else {
            continue;
        };
        if !rest.is_empty() && rest[0] != b'/' {
            continue;
        }
        let Some(link) = sys::lstat(alias) else {
            break;
        };
        if !sys::is_kind(&link, libc::S_IFLNK) {
            break;
        }
        let root = sys::lstat(c"/")?;
        if link.st_uid != 0
            || !sys::is_kind(&root, libc::S_IFDIR)
            || root.st_uid != 0
            || root.st_mode & 0o022 != 0
        {
            return None;
        }
        let resolved = std::fs::canonicalize(alias.to_str().ok()?).ok()?;
        let mut resolved = resolved.into_os_string().into_encoded_bytes();
        let target = sys::lstat(&CString::new(resolved.clone()).ok()?)?;
        if !sys::is_kind(&target, libc::S_IFDIR) || target.st_uid != 0 {
            return None;
        }
        resolved.extend_from_slice(rest);
        return Some(resolved);
    }
    Some(bytes.to_vec())
}

/// Walks to `directory_path` one component at a time without following
/// symlinks, creating what is missing, and makes the last directory private
/// to this user. Each ancestor must be out of other users' control.
///
/// Refusals record a validation text, or leave errno to explain a failed call.
pub(super) fn open_private_directory(directory_path: &CStr) -> Option<OwnedFd> {
    if directory_path.is_empty() {
        return None;
    }
    let path = walk_path(directory_path)?;
    let root = if path[0] == b'/' { c"/" } else { c"." };
    let mut current = sys::open(root, DIRECTORY_FLAGS)?;
    let mut visited = false;
    let mut end = 0;
    for component in path.split(|&byte| byte == b'/') {
        let start = end;
        end = start + component.len() + 1;
        if component.is_empty() || component == b"." {
            continue;
        }
        if component == b".." {
            return None;
        }
        let name = CString::new(component).ok()?;
        if !is_secure_parent(&current) {
            refuse_parent(directory_path, &current, component);
            return None;
        }
        let created = sys::make_directory(&current, &name);
        if !created && sys::errno() != libc::EEXIST {
            return None;
        }
        let next = sys::open_at(&current, &name, DIRECTORY_FLAGS)?;
        let status = sys::fstat(&next)?;
        if !sys::is_kind(&status, libc::S_IFDIR)
            || !is_secure_step(&current, &next, &path[..start + component.len()])
        {
            return None;
        }
        if created
            && !(status.st_uid == sys::euid()
                && sys::chmod(&next, 0o700)
                && sys::acl_clear(&next)
                && sys::acl_is_empty(&next))
        {
            return None;
        }
        current = next;
        visited = true;
    }
    if !visited {
        refuse(directory_path, format_args!("no path components resolved"));
        return None;
    }
    make_private(directory_path, &current).then_some(current)
}

fn make_private(path: &CStr, directory: &OwnedFd) -> bool {
    let Some(status) = sys::fstat(directory)
        .filter(|status| sys::is_kind(status, libc::S_IFDIR))
    else {
        let errno = sys::errno();
        refuse(
            path,
            format_args!("final stat failed or not a directory (errno {errno})"),
        );
        return false;
    };
    if status.st_uid != sys::euid() {
        refuse(
            path,
            format_args!(
                "owner uid {}, expected euid {}",
                status.st_uid,
                sys::euid()
            ),
        );
        return false;
    }
    if !sys::chmod(directory, 0o700) {
        let errno = sys::errno();
        refuse(path, format_args!("chmod 0700 failed (errno {errno})"));
        return false;
    }
    if !sys::acl_clear(directory) {
        refuse(path, format_args!("extended ACL not clearable"));
        return false;
    }
    let mode = sys::fstat(directory).map(|status| sys::mode_bits(&status));
    if mode != Some(0o700) {
        let remedy = if is_wsl_drvfs(directory) {
            format!(". {WSL_DRVFS_REMEDY}")
        } else {
            String::new()
        };
        refuse(
            path,
            format_args!(
                "mode 0{:o} survived chmod, expected 0700{remedy}",
                mode.unwrap_or_else(|| sys::mode_bits(&status))
            ),
        );
        return false;
    }
    if !sys::acl_is_empty(directory) {
        refuse(path, format_args!("extended ACL still present after clear"));
        return false;
    }
    true
}

pub(super) fn secure_private_directory(path: &CStr) -> bool {
    set_validation(b"");
    match open_private_directory(path) {
        Some(directory) => sys::close(directory),
        None => {
            if !has_validation() {
                let errno = sys::errno();
                refuse(
                    path,
                    format_args!(
                        "ancestry component validation failed (errno {errno})"
                    ),
                );
            }
            false
        }
    }
}

fn is_log_name(name: &CStr) -> bool {
    let bytes = name.to_bytes();
    // Two bytes are left for the ".1" of the rotated file.
    (1..=NAME_MAX - 2).contains(&bytes.len())
        && bytes != b"."
        && bytes != b".."
        && !bytes.iter().any(|byte| matches!(byte, b'/' | b'\\'))
}

fn open_log_file(
    directory: &OwnedFd,
    name: &CStr,
) -> Option<(OwnedFd, libc::stat)> {
    let flags = libc::O_WRONLY | libc::O_APPEND | libc::O_NONBLOCK;
    let fd = sys::open_at(directory, name, flags | libc::O_CREAT | libc::O_EXCL)
        .or_else(|| {
            (sys::errno() == libc::EEXIST)
                .then(|| sys::open_at(directory, name, flags))
                .flatten()
        })?;
    if !sys::chmod(&fd, 0o600) {
        return None;
    }
    let status = private_file(directory, name, &fd, 1)?;
    (status.st_size >= 0).then_some((fd, status))
}

/// Moves the log to `<name>.1`, unless either name is not a plain file of
/// this user's.
fn rotate_log(
    directory: &OwnedFd,
    name: &CStr,
    (fd, opened): (OwnedFd, libc::stat),
) -> Option<OwnedFd> {
    let rotated = CString::new([name.to_bytes(), b".1"].concat()).ok()?;
    let own_file = |status: &libc::stat| {
        sys::is_kind(status, libc::S_IFREG)
            && status.st_uid == sys::euid()
            && status.st_nlink == 1
    };
    let destination_ok = match sys::stat_at(directory, &rotated) {
        Some(status) => own_file(&status),
        None => sys::errno() == libc::ENOENT,
    };
    let source_ok = sys::stat_at(directory, name).is_some_and(|status| {
        own_file(&status) && sys::file_id(&status) == sys::file_id(&opened)
    });
    if !destination_ok || !source_ok || !sys::close(fd) {
        return None;
    }
    let raw = directory.as_raw_fd();
    // SAFETY: the descriptor is live and both names are NUL-terminated.
    if unsafe { libc::renameat(raw, name.as_ptr(), raw, rotated.as_ptr()) } != 0
    {
        return None;
    }
    open_log_file(directory, name).map(|(fd, _)| fd)
}

/// Opens `name` in a private directory for appending, after moving a file
/// larger than `rotate_cap` out of the way. C closes the stream.
pub(super) fn open_private_log(
    directory_path: &CStr,
    name: &CStr,
    rotate_cap: usize,
) -> Option<*mut libc::FILE> {
    if !is_log_name(name) || rotate_cap == 0 {
        return None;
    }
    let directory = open_private_directory(directory_path)?;
    let fd = open_log_file(&directory, name).and_then(|(fd, status)| {
        if u64::try_from(status.st_size)
            .is_ok_and(|size| size > rotate_cap as u64)
        {
            rotate_log(&directory, name, (fd, status))
        } else {
            Some(fd)
        }
    });
    let stream = fd.and_then(|fd| {
        // SAFETY: the descriptor is live. The stream owns it on success only.
        let stream = unsafe { libc::fdopen(fd.as_raw_fd(), c"ab".as_ptr()) };
        (!stream.is_null()).then(|| {
            let _owned_by_stream = fd.into_raw_fd();
            stream
        })
    });
    sys::sync_file(&directory);
    stream
}
