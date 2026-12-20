use std::ffi::{CStr, CString, c_char, c_int, c_uint};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::clients::{EditTarget, config_edit_target_open};
use crate::ffi_output;

use super::{Invalid, MAX_BYTES, Result, parser::validate_document};

#[cfg(unix)]
#[path = "unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "windows.rs"]
mod platform;

pub(super) fn invalid_path() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "unsafe configuration path or file",
    )
}

unsafe extern "C" {
    fn cbm_mkdir_p_ex(path: *const c_char, mode: c_int, policy: c_uint) -> bool;
}

/// The file an edit may operate on, with its resolved path as a C string.
struct Target {
    resolved: EditTarget,
    path: CString,
}

impl Target {
    fn open(path: &CStr) -> io::Result<Self> {
        let resolved = config_edit_target_open(&platform::path(path)?)
            .map_err(|_| invalid_path())?;
        let (EditTarget::Direct(real) | EditTarget::Followed { path: real, .. }) =
            &resolved;
        let path = CString::new(real.as_os_str().as_encoded_bytes())
            .map_err(|_| invalid_path())?;
        Ok(Self { resolved, path })
    }

    fn path(&self) -> &CStr {
        &self.path
    }

    fn followed(&self) -> bool {
        matches!(self.resolved, EditTarget::Followed { .. })
    }
}

/// Race points a test can interrupt, in the order publish reaches them.
#[cfg(test)]
pub(super) mod hooks {
    use std::cell::RefCell;
    use std::ffi::CStr;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(in super::super) enum Phase {
        Precommit,
        Prepublish,
    }

    type Hook = (Phase, Box<dyn FnOnce(&CStr)>);

    thread_local! {
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    /// Run `action` once with the resolved path when publish reaches `phase`.
    pub(in super::super) fn hook(
        phase: Phase,
        action: impl FnOnce(&CStr) + 'static,
    ) {
        HOOK.with(|slot| {
            assert!(slot.replace(Some((phase, Box::new(action)))).is_none())
        });
    }

    pub(super) fn run(phase: Phase, path: &CStr) {
        let action = HOOK.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.as_ref().is_some_and(|(at, _)| *at == phase) {
                slot.take().map(|(_, action)| action)
            } else {
                None
            }
        });
        if let Some(action) = action {
            action(path);
        }
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Snapshot {
    identity: Option<platform::Identity>,
    bytes: Vec<u8>,
}

impl Snapshot {
    pub(super) fn read(path: &CStr) -> io::Result<Self> {
        let Some(mut file) = platform::reader(path)? else {
            return Ok(Self {
                identity: None,
                bytes: Vec::new(),
            });
        };
        let before = platform::Identity::read(&file)?;
        let mut bytes = vec![0; before.len()];
        file.read_exact(&mut bytes)?;
        if platform::Identity::read(&file)? != before {
            return Err(invalid_path());
        }
        platform::close(file)?;
        Ok(Self {
            identity: Some(before),
            bytes,
        })
    }

    pub(super) fn content(&self) -> Option<&[u8]> {
        self.identity.as_ref().map(|_| self.bytes.as_slice())
    }
}

fn parent(path: &CStr) -> CString {
    let bytes = path.to_bytes();
    let end = bytes
        .iter()
        .rposition(|&byte| byte == b'/' || (cfg!(windows) && byte == b'\\'));
    let bytes = match end {
        None => b".",
        Some(0) => b"/",
        Some(i) => &bytes[..i],
    };
    CString::new(bytes).expect("a C string prefix contains no NUL")
}

pub(super) fn write(path: &CStr, old: &Snapshot, updated: &[u8]) -> Result<()> {
    validate_document(updated)?;
    publish(path, old, updated).map_err(|_| Invalid)
}

fn publish(path: &CStr, old: &Snapshot, updated: &[u8]) -> io::Result<()> {
    let target = Target::open(path)?;
    let resolved = target.path();
    if !target.followed() {
        let parent = parent(resolved);
        // SAFETY: parent is NUL-terminated. Bit 0 is CBM_MKDIR_FOLLOW_OWNED.
        if parent.to_bytes() != b"."
            && !unsafe { cbm_mkdir_p_ex(ffi_output::c_str(&parent), 0o755, 1) }
        {
            return Err(invalid_path());
        }
    }

    let (mut temp, mut file) = Temp::create(&target)?;
    file.write_all(updated)?;
    platform::prepare(&file, old.identity.as_ref())?;
    file.sync_all()?;
    platform::close(file)?;
    let staged = Snapshot::read(&temp.name)?;
    if staged.content() != Some(updated) {
        return Err(invalid_path());
    }

    #[cfg(test)]
    hooks::run(hooks::Phase::Precommit, resolved);
    if Snapshot::read(resolved)? != *old {
        return Err(invalid_path());
    }
    #[cfg(test)]
    hooks::run(hooks::Phase::Prepublish, resolved);
    if Snapshot::read(resolved)? != *old || Snapshot::read(&temp.name)? != staged
    {
        return Err(invalid_path());
    }

    platform::publish(&target, &temp, old.identity.is_some())?;
    temp.published = true;
    Ok(())
}

struct Temp<'a> {
    target: &'a Target,
    name: CString,
    path: PathBuf,
    published: bool,
}

impl<'a> Temp<'a> {
    fn create(target: &'a Target) -> io::Result<(Self, File)> {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        for _ in 0..64 {
            let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let mut bytes = target.path().to_bytes().to_vec();
            bytes.extend_from_slice(
                format!(".cbm.tmp.{}.{sequence}", std::process::id()).as_bytes(),
            );
            let name = CString::new(bytes)
                .expect("a C path plus suffix contains no NUL");
            let path = platform::path(&name)?;
            match platform::create_temp(target, &name, &path) {
                Ok(file) => {
                    return Ok((
                        Self {
                            target,
                            name,
                            path,
                            published: false,
                        },
                        file,
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }
}

impl Drop for Temp<'_> {
    fn drop(&mut self) {
        if !self.published {
            platform::discard(self.target, &self.name, &self.path);
        }
    }
}
