//! The deterministic paths of one daemon instance.

use std::ffi::{CStr, CString, c_char, c_int};
use std::mem;
use std::os::fd::OwnedFd;

use super::sys::{self, FileId};
use super::{private_dir, valid_instance_key};
use crate::ffi_output;

unsafe extern "C" {
    fn cbm_canonical_path(
        path: *const c_char,
        out: *mut c_char,
        size: usize,
    ) -> c_int;
}

const PATH_CAPACITY: usize = 4096;
#[cfg(target_os = "macos")]
const DEFAULT_PARENT: &CStr = c"/private/tmp"; // /tmp is a symlink on macOS.
#[cfg(not(target_os = "macos"))]
const DEFAULT_PARENT: &CStr = c"/tmp";

/// Every file name derived from an instance key.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Names {
    /// The stable name clients connect to.
    pub(super) socket: CString,
    /// The generation's own name for the same socket inode.
    pub(super) anchor: CString,
    /// The committed record of the published socket.
    pub(super) identity: CString,
    /// The record of a publication in progress.
    pub(super) pending: CString,
    /// The startup lock of builds before startup-v2.
    pub(super) legacy_lock: CString,
    pub(super) startup_lock: CString,
    pub(super) lifetime_lock: CString,
}

impl Names {
    fn new(key: &str) -> Option<Self> {
        let name = |suffix| CString::new(format!("cbm-{key}.{suffix}")).ok();
        Some(Self {
            socket: name("sock")?,
            anchor: name("anc")?,
            identity: name("sock.identity")?,
            pending: name("sock.pending")?,
            legacy_lock: name("lock")?,
            startup_lock: name("startup-v2.lock")?,
            lifetime_lock: name("lifetime.lock")?,
        })
    }
}

/// An instance's names inside its runtime directory. The open directory is
/// the authority: a path that stops naming it invalidates the endpoint.
pub struct Endpoint {
    pub(super) runtime_dir: CString,
    pub(super) address: CString,
    pub(super) anchor_address: CString,
    pub(super) names: Names,
    pub(super) directory: OwnedFd,
    pub(super) directory_id: FileId,
}

impl Endpoint {
    pub(super) fn new(key: &CStr, parent: Option<&CStr>) -> Option<Self> {
        if !valid_instance_key(key.to_bytes()) {
            return None;
        }
        let names = Names::new(key.to_str().ok()?)?;
        let parent = canonical(parent.unwrap_or(DEFAULT_PARENT))?;
        if !sys::is_kind(&sys::lstat(&parent)?, libc::S_IFDIR) {
            return None;
        }
        let user_dir = format!("cbm-daemon-{}", sys::euid());
        let runtime_dir = join(&parent, user_dir.as_bytes())?;
        let directory = private_dir::open_private_directory(&runtime_dir)?;
        let status = private_dir::private_directory(&directory, &runtime_dir)?;
        let address = join(&runtime_dir, names.socket.to_bytes())?;
        let anchor_address = join(&runtime_dir, names.anchor.to_bytes())?;
        if socket_address(&address).is_none() {
            super::diagnostics::set_validation(
                b"daemon socket path too long. Use a shorter --home DIR or CBM_RUNTIME_DIR."
            );
            return None;
        }
        socket_address(&anchor_address)?;
        Some(Self {
            runtime_dir,
            address,
            anchor_address,
            names,
            directory,
            directory_id: sys::file_id(&status),
        })
    }

    /// True while the runtime path still names the directory opened at first,
    /// private to this user.
    pub(super) fn is_valid(&self) -> bool {
        private_dir::private_directory(&self.directory, &self.runtime_dir)
            .is_some_and(|status| sys::file_id(&status) == self.directory_id)
    }

    /// A copy with its own directory descriptor.
    pub(super) fn duplicate(&self) -> Option<Self> {
        Some(Self {
            runtime_dir: self.runtime_dir.clone(),
            address: self.address.clone(),
            anchor_address: self.anchor_address.clone(),
            names: self.names.clone(),
            directory: sys::duplicate(&self.directory)?,
            directory_id: self.directory_id,
        })
    }

    pub(super) fn is_same_namespace(&self, other: &Self) -> bool {
        self.directory_id == other.directory_id
            && self.names == other.names
            && self.anchor_address == other.anchor_address
    }
}

fn canonical(path: &CStr) -> Option<CString> {
    let mut resolved = [0u8; PATH_CAPACITY];
    // SAFETY: the input is NUL-terminated and the output has the length given.
    let found = unsafe {
        cbm_canonical_path(
            ffi_output::c_str(path),
            resolved.as_mut_ptr().cast(),
            resolved.len(),
        )
    } != 0;
    let resolved = CStr::from_bytes_until_nul(&resolved).ok()?;
    (found && !resolved.is_empty()).then(|| resolved.to_owned())
}

fn join(parent: &CStr, name: &[u8]) -> Option<CString> {
    let mut path = parent.to_bytes().to_vec();
    if path.last() != Some(&b'/') {
        path.push(b'/');
    }
    path.extend_from_slice(name);
    CString::new(path).ok()
}

/// Builds the address of `path`, which must fit `sun_path` with its NUL.
pub(super) fn socket_address(
    path: &CStr,
) -> Option<(libc::sockaddr_un, libc::socklen_t)> {
    let bytes = path.to_bytes_with_nul();
    // SAFETY: sockaddr_un is plain data, for which zero is a valid value.
    let mut address: libc::sockaddr_un = unsafe { mem::zeroed() };
    if path.is_empty() || bytes.len() > address.sun_path.len() {
        return None;
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (slot, byte) in address.sun_path.iter_mut().zip(bytes) {
        *slot = *byte as c_char;
    }
    let length = mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len();
    #[cfg(target_os = "macos")]
    {
        address.sun_len = length as u8;
    }
    Some((address, length as libc::socklen_t))
}
