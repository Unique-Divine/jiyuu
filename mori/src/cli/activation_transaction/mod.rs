//! Reversible removal of the installed executable.

use std::ffi::{CStr, CString};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
#[path = "unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "windows.rs"]
mod platform;
#[path = "refusal.rs"]
mod refusal;

use platform::{Directory, Identity};
pub(crate) use refusal::refusal_note;

/// The codes are the ones the install commands report.
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Ok = 0,
    Deferred = 1,
    InvalidArgument = -1,
    Io = -3,
    InvalidState = -4,
    RollbackFailed = -6,
}

impl Status {
    pub(crate) fn describe(self) -> &'static str {
        match self {
            Self::Ok => "activation transaction completed",
            Self::Deferred => {
                "activation completed; old executable cleanup was deferred"
            }
            Self::InvalidArgument => "invalid activation transaction argument",
            Self::Io => "activation transaction I/O failed",
            Self::InvalidState => "activation transaction is in the wrong state",
            Self::RollbackFailed => {
                "activation failed and the retained backup could not be restored"
            }
        }
    }
}

#[derive(PartialEq, Eq)]
enum State {
    Staged,
    Committed,
    RolledBack,
    Finalized,
    Deferred,
    Recovery,
}

struct Entry {
    path: CString,
    #[cfg(unix)]
    name: CString,
}

impl Entry {
    fn split(path: &CStr) -> Result<(CString, Self), Status> {
        let bytes = path.to_bytes();
        if bytes.is_empty() || matches!(bytes.last(), Some(b'/' | b'\\')) {
            return Err(Status::InvalidArgument);
        }
        let separator = bytes
            .iter()
            .rposition(|&c| c == b'/' || (cfg!(windows) && c == b'\\'));
        let (directory, name) = match separator {
            None => (b".".as_slice(), bytes),
            Some(at) => {
                let root =
                    at == 0 || (cfg!(windows) && at == 2 && bytes[1] == b':');
                (&bytes[..at + usize::from(root)], &bytes[at + 1..])
            }
        };
        if matches!(name, b"." | b"..") {
            return Err(Status::InvalidArgument);
        }
        Ok((
            cstring(directory),
            Self {
                path: path.to_owned(),
                #[cfg(unix)]
                name: cstring(name),
            },
        ))
    }
}

fn cstring(bytes: &[u8]) -> CString {
    CString::new(bytes).expect("substring of a C string has no interior NUL")
}

struct Asset {
    entry: Entry,
    identity: Identity,
    exists: bool,
}

/// Removal of one executable. Commit moves the target to a backup in the
/// same directory, close puts it back, and finalize deletes it.
pub(crate) struct Transaction {
    directory: Directory,
    target: Entry,
    original: Option<Identity>,
    state: State,
    backup: Option<Asset>,
    backup_holds_original: bool,
}

fn refused() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "activation filesystem check refused",
    )
}

impl Transaction {
    /// Check the directory of `path` and reserve the backup name. A refusal
    /// leaves its reason in `refusal_note`.
    pub(crate) fn stage_removal(path: &CStr) -> Result<Self, Status> {
        refusal::clear();
        let (directory, target) = Entry::split(path)?;
        let directory = Directory::open(directory).map_err(|_| Status::Io)?;
        let original = directory.snapshot(&target, 1).map_err(|_| {
            refusal::note("target-entry-snapshot", "os 0", None);
            Status::Io
        })?;
        let mut tx = Self {
            directory,
            target,
            original,
            state: State::Staged,
            backup: None,
            backup_holds_original: false,
        };
        if original.is_some() {
            tx.reserve_backup()?;
        }
        Ok(tx)
    }

    fn reserve_backup(&mut self) -> Result<(), Status> {
        static SEQUENCE: AtomicU64 = AtomicU64::new(1);
        let directory = self.directory.path().to_bytes();
        for _ in 0..1024 {
            let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let name = format!(".cbm-backup-{}-{sequence}", std::process::id());
            let mut path = directory.to_vec();
            if !matches!(path.last(), Some(b'/' | b'\\')) {
                path.push(if cfg!(windows) { b'\\' } else { b'/' });
            }
            path.extend_from_slice(name.as_bytes());
            let entry = Entry {
                path: cstring(&path),
                #[cfg(unix)]
                name: cstring(name.as_bytes()),
            };
            let (file, identity) = match self.directory.create(&entry) {
                Ok(created) => created,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    continue;
                }
                Err(_) => return Err(Status::Io),
            };
            self.backup = Some(Asset {
                entry,
                identity,
                exists: true,
            });
            let sync = platform::sync_file(&file);
            let close = platform::close(file);
            if sync
                .and(close)
                .and_then(|()| self.directory.sync())
                .is_err()
            {
                let _ = self.discard();
                return Err(Status::Io);
            }
            return Ok(());
        }
        Err(Status::Io)
    }

    fn discard(&mut self) -> Result<(), Status> {
        let mut clean = true;
        if let Some(backup) = self
            .backup
            .as_mut()
            .filter(|backup| !self.backup_holds_original && backup.exists)
        {
            if self
                .directory
                .unlink_expected(&backup.entry, backup.identity, false)
                .is_ok()
            {
                backup.exists = false;
            } else {
                clean = false;
            }
        }
        let synced = self.directory.sync().is_ok();
        if clean && synced {
            Ok(())
        } else {
            Err(Status::Io)
        }
    }

    pub(crate) fn commit(&mut self) -> Result<(), Status> {
        if self.state != State::Staged {
            return Err(Status::InvalidState);
        }
        if self
            .directory
            .snapshot(&self.target, 1)
            .map_err(|_| Status::Io)?
            != self.original
        {
            return Err(Status::Io);
        }
        if let Some(original) = self.original {
            let backup = self.backup.as_mut().ok_or(Status::Io)?;
            if !backup.exists
                || !self.directory.matches(&backup.entry, backup.identity, 1)
            {
                return Err(Status::Io);
            }
            self.directory
                .rename(&self.target, &backup.entry, true)
                .map_err(|_| Status::Io)?;
            backup.identity = original;
            self.backup_holds_original = true;
        }
        self.state = State::Committed;
        if self
            .directory
            .revalidate()
            .and_then(|()| self.directory.sync())
            .is_err()
        {
            return Err(if self.restore().is_ok() {
                Status::Io
            } else {
                Status::RollbackFailed
            });
        }
        Ok(())
    }

    fn restore(&mut self) -> Result<(), Status> {
        if self.restore_target().is_err() {
            self.state = State::Recovery;
            return Err(Status::RollbackFailed);
        }
        self.state = State::RolledBack;
        self.directory.sync().map_err(|_| Status::Io)
    }

    fn restore_target(&mut self) -> io::Result<()> {
        if self.original.is_none() {
            return Ok(());
        }
        let backup = self
            .backup
            .as_mut()
            .filter(|_| self.backup_holds_original)
            .ok_or_else(refused)?;
        // An entry that appeared at the target since commit is not ours.
        if !self.directory.matches(&backup.entry, backup.identity, 1)
            || self.directory.snapshot(&self.target, 1)?.is_some()
        {
            return Err(refused());
        }
        self.directory.rename(&backup.entry, &self.target, false)?;
        backup.exists = false;
        self.backup_holds_original = false;
        Ok(())
    }

    /// Delete the backup. `Deferred` means the system deletes it later.
    pub(crate) fn finalize(&mut self) -> Result<Status, Status> {
        if self.state != State::Committed {
            return Err(Status::InvalidState);
        }
        self.directory.revalidate().map_err(|_| Status::Io)?;
        if self.backup_holds_original {
            let backup = self.backup.as_mut().ok_or(Status::Io)?;
            if self
                .directory
                .unlink_expected(&backup.entry, backup.identity, true)
                .map_err(|_| Status::Io)?
            {
                self.state = State::Deferred;
                return Ok(Status::Deferred);
            }
            backup.exists = false;
            self.backup_holds_original = false;
        }
        self.directory.sync().map_err(|_| Status::Io)?;
        self.state = State::Finalized;
        Ok(Status::Ok)
    }

    /// Restore a committed removal that was not finalized and drop the
    /// reserved backup. After an error the caller may close again.
    pub(crate) fn close(&mut self) -> Result<(), Status> {
        if matches!(self.state, State::Committed | State::Recovery) {
            self.restore()?;
        }
        if matches!(self.state, State::Staged | State::RolledBack) {
            self.discard()?;
        }
        Ok(())
    }

    /// The backup a deferred finalize left for the system to delete.
    pub(crate) fn deferred_path(&self) -> Option<&CStr> {
        self.backup
            .as_ref()
            .filter(|_| self.state == State::Deferred)
            .map(|backup| backup.entry.path.as_c_str())
    }
}

#[cfg(all(test, unix, not(feature = "native-engine-abi")))]
#[path = "test_shims.rs"]
mod test_shims;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
