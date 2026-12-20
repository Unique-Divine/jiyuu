use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

pub enum EditTarget {
    Direct(PathBuf),
    Followed {
        path: PathBuf,
        base: PathBuf,
        parent: File,
        file: File,
    },
}

fn invalid() -> io::Error {
    io::Error::from_raw_os_error(libc::EINVAL)
}

fn valid_path(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    !bytes.is_empty() && bytes.len() < 4096 && !bytes.contains(&0)
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::ffi::{CStr, CString};
    use std::fs::OpenOptions;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};

    thread_local! {
        static ROOTS: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
        static UID: Cell<Option<u32>> = const { Cell::new(None) };
        static IDENTITY_SKEW: Cell<bool> = const { Cell::new(false) };
    }

    pub(super) fn add_root(root: &Path) -> io::Result<()> {
        if !valid_path(root) {
            return Err(invalid());
        }
        let root = root.canonicalize()?;
        if !valid_path(&root) {
            return Err(invalid());
        }
        ROOTS.with_borrow_mut(|roots| {
            if roots.len() >= 4 {
                return Err(invalid());
            }
            roots.push(root);
            Ok(())
        })
    }

    pub(super) fn clear() {
        ROOTS.with_borrow_mut(|roots| *roots = Vec::new());
    }

    pub(super) fn set_uid(uid: Option<u32>) {
        UID.set(uid);
    }

    pub(super) fn set_identity_skew(set: bool) {
        IDENTITY_SKEW.set(set);
    }

    fn invoking_uid() -> u32 {
        UID.get().unwrap_or_else(|| {
            // SAFETY: geteuid has no preconditions.
            unsafe { libc::geteuid() }
        })
    }

    fn owner(what: &str, owner: u32, self_uid: u32) -> String {
        format!(
            "{what} owned by uid {owner}, not the invoking user (uid {self_uid})"
        )
    }

    fn link_in_root(path: &Path) -> bool {
        let parent = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let Ok(parent) = parent.canonicalize() else {
            return false;
        };
        ROOTS.with_borrow(|roots| {
            roots.iter().any(|root| parent.starts_with(root))
        })
    }

    pub(super) fn classify(path: &Path) -> Result<EditTarget, Option<String>> {
        if !valid_path(path) {
            return Err(None);
        }
        let Ok(link) = path.symlink_metadata() else {
            return Ok(EditTarget::Direct(path.to_owned()));
        };
        if !link.file_type().is_symlink() {
            return Ok(EditTarget::Direct(path.to_owned()));
        }
        let refusal = |text: &str| Err(Some(text.to_owned()));
        if !link_in_root(path) {
            return refusal(if ROOTS.with_borrow(Vec::is_empty) {
                "symlinks are not followed by this command"
            } else {
                "symlink outside the opted-in configuration roots"
            });
        }
        let uid = invoking_uid();
        if uid == 0 && link.uid() != 0 {
            return Err(Some(format!(
                "symlink owned by uid {} is not followed by a root process",
                link.uid()
            )));
        }
        if link.uid() != uid {
            return Err(Some(owner("symlink", link.uid(), uid)));
        }
        let resolved = path
            .canonicalize()
            .map_err(|_| Some("dangling symlink".into()))?;
        let state = resolved
            .metadata()
            .map_err(|_| Some("dangling symlink".into()))?;
        if !state.is_file() {
            return refusal(if state.is_dir() {
                "symlink to a directory"
            } else {
                "symlink to a special file"
            });
        }
        if state.uid() != uid {
            return Err(Some(owner("symlink target", state.uid(), uid)));
        }
        let (Some(parent), Some(base)) =
            (resolved.parent(), resolved.file_name())
        else {
            return refusal("symlink target path is too long");
        };
        if !valid_path(&resolved)
            || base.as_bytes().len() >= 256
            || !valid_path(parent)
        {
            return refusal("symlink target path is too long");
        }
        let base = base.to_owned();
        let parent = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(parent)
            .map_err(|_| {
                Some(
                    "parent directory of the symlink target cannot be opened"
                        .into(),
                )
            })?;
        let directory = parent.metadata().map_err(|_| {
            Some(
                "parent directory of the symlink target cannot be opened".into(),
            )
        })?;
        if !directory.is_dir() {
            return refusal(
                "parent directory of the symlink target cannot be opened",
            );
        }
        if directory.uid() != uid && directory.uid() != 0 {
            return Err(Some(format!(
                "parent directory of the symlink target is owned by uid {}",
                directory.uid()
            )));
        }
        if directory.mode() & 0o002 != 0 && directory.mode() & 0o1000 == 0 {
            return refusal(
                "parent directory of the symlink target is writable by others",
            );
        }
        let base_c = CString::new(base.as_bytes())
            .map_err(|_| Some("symlink target path is too long".into()))?;
        let file = openat(
            parent.as_raw_fd(),
            &base_c,
            libc::O_RDONLY
                | libc::O_NOFOLLOW
                | libc::O_NONBLOCK
                | libc::O_CLOEXEC,
            0,
        )
        .map_err(|_| {
            Some("symlink target cannot be opened beside its parent".into())
        })?;
        let opened = file.metadata().map_err(|_| {
            Some("symlink target cannot be opened beside its parent".into())
        })?;
        if !opened.is_file() {
            return refusal("symlink target is not a regular file");
        }
        if opened.uid() != uid {
            return refusal(
                "symlink target changed owner while it was being checked",
            );
        }
        if opened.nlink() != 1 {
            return refusal("symlink target is hard-linked");
        }
        if opened.dev() != state.dev()
            || opened.ino() != state.ino()
            || IDENTITY_SKEW.get()
        {
            return refusal("symlink target changed while it was being checked");
        }
        Ok(EditTarget::Followed {
            path: resolved,
            base: PathBuf::from(base),
            parent,
            file,
        })
    }

    fn openat(
        dirfd: RawFd,
        name: &CStr,
        flags: i32,
        mode: u32,
    ) -> io::Result<File> {
        // SAFETY: dirfd is pinned by the caller and name is terminated.
        let fd = unsafe {
            libc::openat(dirfd, name.as_ptr(), flags, mode as libc::mode_t)
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat returned a new owned descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub(super) fn temp(
        dirfd: RawFd,
        name: &CStr,
        mode: u32,
    ) -> io::Result<File> {
        openat(
            dirfd,
            name,
            libc::O_WRONLY
                | libc::O_CREAT
                | libc::O_EXCL
                | libc::O_NOFOLLOW
                | libc::O_CLOEXEC,
            mode,
        )
    }

    pub(super) fn commit(
        dirfd: RawFd,
        base: &CStr,
        name: &CStr,
    ) -> io::Result<()> {
        // SAFETY: dirfd is pinned and both names are terminated directory entries.
        if unsafe { libc::renameat(dirfd, name.as_ptr(), dirfd, base.as_ptr()) }
            != 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: dirfd remains open after rename.
        if unsafe { libc::fsync(dirfd) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn unlink(dirfd: RawFd, name: &CStr) -> io::Result<()> {
        // SAFETY: dirfd is pinned and the name is terminated.
        if unsafe { libc::unlinkat(dirfd, name.as_ptr(), 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

pub fn config_edit_path_follow_add_root(root: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        unix::add_root(root)
    }
    #[cfg(windows)]
    {
        let _ = root;
        Ok(())
    }
}

pub fn config_edit_path_follow_clear() {
    #[cfg(unix)]
    unix::clear();
}

fn classify(path: &Path) -> Result<EditTarget, Option<String>> {
    #[cfg(unix)]
    {
        unix::classify(path)
    }
    #[cfg(windows)]
    {
        if valid_path(path) {
            Ok(EditTarget::Direct(path.to_owned()))
        } else {
            Err(None)
        }
    }
}

pub fn config_edit_target_open(path: &Path) -> io::Result<EditTarget> {
    classify(path).map_err(|reason| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            reason.unwrap_or_default(),
        )
    })
}

pub fn config_edit_path_refusal(path: &Path) -> Option<String> {
    classify(path).err().flatten()
}

/// Test seam: classify links as if `uid` ran the command.
#[cfg(all(test, unix))]
pub(crate) fn set_invoking_uid_for_test(uid: Option<u32>) {
    unix::set_uid(uid);
}

/// Test seam: report the opened target as a different file than the one
/// the path resolved to.
#[cfg(all(test, unix))]
pub(crate) fn set_identity_skew_for_test(set: bool) {
    unix::set_identity_skew(set);
}

#[cfg(unix)]
fn temp_name(name: &OsStr) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.contains(&b'/') {
        return Err(invalid());
    }
    std::ffi::CString::new(bytes).map_err(|_| invalid())
}

impl EditTarget {
    pub fn create_temp(&self, name: &OsStr, mode: u32) -> io::Result<File> {
        #[cfg(windows)]
        let _ = (name, mode);
        #[cfg(unix)]
        if let Self::Followed { parent, .. } = self {
            use std::os::unix::io::AsRawFd;
            return unix::temp(parent.as_raw_fd(), &temp_name(name)?, mode);
        }
        Err(invalid())
    }

    pub fn commit(&self, name: &OsStr) -> io::Result<()> {
        #[cfg(windows)]
        let _ = name;
        #[cfg(unix)]
        if let Self::Followed { parent, base, .. } = self {
            use std::os::unix::io::AsRawFd;
            return unix::commit(
                parent.as_raw_fd(),
                &temp_name(base.as_os_str())?,
                &temp_name(name)?,
            );
        }
        Err(invalid())
    }

    pub fn unlink(&self, name: &OsStr) -> io::Result<()> {
        #[cfg(windows)]
        let _ = name;
        #[cfg(unix)]
        if let Self::Followed { parent, .. } = self {
            use std::os::unix::io::AsRawFd;
            return unix::unlink(parent.as_raw_fd(), &temp_name(name)?);
        }
        Err(invalid())
    }
}

#[path = "config_path_ffi.rs"]
pub(crate) mod ffi;

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn config_paths_follow_only_owned_links_under_opted_in_roots() {
        let root = std::env::temp_dir()
            .join(format!("mori-config-path-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let target = root.join("target");
        let link = root.join("config");
        std::fs::write(&target, "old").unwrap();
        symlink(&target, &link).unwrap();
        config_edit_path_follow_clear();
        assert_eq!(
            config_edit_path_refusal(&link).as_deref(),
            Some("symlinks are not followed by this command")
        );
        config_edit_path_follow_add_root(&root).unwrap();
        let opened = config_edit_target_open(&link).unwrap();
        assert!(matches!(opened, EditTarget::Followed { .. }));
        let mut temp = opened.create_temp(OsStr::new("stage"), 0o600).unwrap();
        use std::io::Write;
        temp.write_all(b"new").unwrap();
        temp.sync_all().unwrap();
        drop(temp);
        opened.commit(OsStr::new("stage")).unwrap();
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        let hardlink = root.join("hardlink");
        std::fs::hard_link(&target, &hardlink).unwrap();
        assert_eq!(
            config_edit_path_refusal(&link).as_deref(),
            Some("symlink target is hard-linked")
        );
        config_edit_path_follow_clear();
        drop(opened);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
