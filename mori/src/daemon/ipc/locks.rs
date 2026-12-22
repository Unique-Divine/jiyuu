//! Advisory locks that decide which process may start, run or replace a
//! daemon.
//!
//! The startup and participant locks use flock, which a forked child shares.
//! The lifetime lock uses fcntl, which it does not: a child must never appear
//! to hold its parent's reservation. Two consequences follow for fcntl. It is
//! scoped to (process, inode), so closing any descriptor of the lock file
//! releases it, and this process must never open that file again while it
//! holds the lock. The in-process registry answers for it instead.

use std::ffi::{CStr, CString};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::endpoint::Endpoint;
use super::private_dir::{private_file, private_file_at};
use super::publication;
use super::sys::{self, Attempt, FileId, Refused};

struct ClaimEntry {
    directory: FileId,
    name: CString,
    shared: bool,
}

impl ClaimEntry {
    fn names(&self, endpoint: &Endpoint, name: &CStr) -> bool {
        self.directory == endpoint.directory_id && *self.name == *name
    }
}

/// Locks this process holds. The kernel would grant some of them twice.
static CLAIMS: Mutex<Vec<Arc<ClaimEntry>>> = Mutex::new(Vec::new());

fn claims() -> MutexGuard<'static, Vec<Arc<ClaimEntry>>> {
    CLAIMS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One entry of [`CLAIMS`], removed on drop.
pub(super) struct Claim(Arc<ClaimEntry>);

impl Claim {
    fn take(endpoint: &Endpoint, name: &CStr, shared: bool) -> Option<Self> {
        let mut claims = claims();
        if claims.iter().any(|entry| {
            entry.names(endpoint, name) && !(shared && entry.shared)
        }) {
            return None;
        }
        let entry = Arc::new(ClaimEntry {
            directory: endpoint.directory_id,
            name: name.to_owned(),
            shared,
        });
        claims.push(Arc::clone(&entry));
        Some(Self(entry))
    }

    fn exists(endpoint: &Endpoint, name: &CStr) -> bool {
        claims().iter().any(|entry| entry.names(endpoint, name))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        claims().retain(|entry| !Arc::ptr_eq(entry, &self.0));
    }
}

/// Opens a lock file, creating it private to this user.
fn open_lock_file(endpoint: &Endpoint, name: &CStr) -> Result<OwnedFd, Refused> {
    sys::open_at(&endpoint.directory, name, libc::O_RDWR | libc::O_CREAT)
        .filter(|fd| sys::chmod(fd, 0o600) && is_lock_file(endpoint, name, fd))
        .ok_or(Refused)
}

fn is_lock_file(endpoint: &Endpoint, name: &CStr, fd: &OwnedFd) -> bool {
    private_file(&endpoint.directory, name, fd, 1).is_some()
        && endpoint.is_valid()
}

fn flock(fd: &OwnedFd, operation: libc::c_int) -> bool {
    // SAFETY: the descriptor is live.
    sys::retry_interrupted(|| unsafe { libc::flock(fd.as_raw_fd(), operation) })
}

fn is_contention(error: libc::c_int) -> bool {
    error == libc::EWOULDBLOCK || error == libc::EAGAIN
}

/// A held flock. Dropping it unlocks, closes and then gives up the claim, so
/// only the process that took it may drop it.
struct NamedLock {
    fd: OwnedFd,
    claim: Claim,
}

impl NamedLock {
    fn try_acquire(
        endpoint: &Endpoint,
        name: &CStr,
        shared: bool,
    ) -> Attempt<Self> {
        if !endpoint.is_valid() {
            return Err(Refused);
        }
        let Some(claim) = Claim::take(endpoint, name, shared) else {
            let safe = private_file_at(&endpoint.directory, name, 1).is_some()
                && endpoint.is_valid();
            return if safe { Ok(None) } else { Err(Refused) };
        };
        let fd = open_lock_file(endpoint, name)?;
        if !flock(&fd, lock_operation(shared)) {
            let contended = is_contention(sys::errno());
            return if is_lock_file(endpoint, name, &fd) && contended {
                Ok(None)
            } else {
                Err(Refused)
            };
        }
        let lock = Self { fd, claim };
        if is_lock_file(endpoint, name, &lock.fd) {
            Ok(Some(lock))
        } else {
            Err(Refused)
        }
    }

    /// Proves this process still holds the lock on the file `name` names.
    fn is_retained(
        &self,
        endpoint: &Endpoint,
        name: &CStr,
        shared: bool,
        owner: libc::pid_t,
    ) -> bool {
        endpoint.is_valid()
            && self.claim.0.shared == shared
            && owner == sys::pid()
            && self.claim.0.names(endpoint, name)
            && Claim::exists(endpoint, name)
            && private_file(&endpoint.directory, name, &self.fd, 1).is_some()
            && flock(&self.fd, lock_operation(shared))
    }
}

fn lock_operation(shared: bool) -> libc::c_int {
    libc::LOCK_NB | if shared { libc::LOCK_SH } else { libc::LOCK_EX }
}

impl Drop for NamedLock {
    fn drop(&mut self) {
        flock(&self.fd, libc::LOCK_UN);
    }
}

fn whole_file(kind: libc::c_int) -> libc::flock {
    // SAFETY: flock is plain data, for which zero is a valid value.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = kind as libc::c_short;
    lock.l_whence = libc::SEEK_SET as libc::c_short;
    lock
}

fn set_record_lock(fd: &OwnedFd, kind: libc::c_int) -> bool {
    let lock = whole_file(kind);
    sys::retry_interrupted(|| {
        // SAFETY: the descriptor is live and the request outlives the call.
        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETLK, &raw const lock) }
    })
}

/// Holds the endpoint for one daemon generation, from before the daemon
/// builds any state until its listener is gone.
pub struct LifetimeReservation {
    fd: OwnedFd,
    claim: Claim,
    owner: libc::pid_t,
}

impl LifetimeReservation {
    pub(super) fn try_acquire(endpoint: &Endpoint) -> Attempt<Self> {
        let name = &endpoint.names.lifetime_lock;
        if !endpoint.is_valid() {
            return Err(Refused);
        }
        let Some(claim) = Claim::take(endpoint, name, false) else {
            // Do not open the file to check it: see the module comment.
            return if endpoint.is_valid() {
                Ok(None)
            } else {
                Err(Refused)
            };
        };
        let fd = open_lock_file(endpoint, name)?;
        if !set_record_lock(&fd, libc::F_WRLCK as _) {
            let error = sys::errno();
            let contended = error == libc::EACCES || error == libc::EAGAIN;
            return if is_lock_file(endpoint, name, &fd) && contended {
                Ok(None)
            } else {
                Err(Refused)
            };
        }
        let reservation = Self {
            fd,
            claim,
            owner: sys::pid(),
        };
        if is_lock_file(endpoint, name, &reservation.fd) {
            Ok(Some(reservation))
        } else {
            Err(Refused)
        }
    }

    /// Reports whether any process holds the reservation, without taking it.
    pub(super) fn probe(endpoint: &Endpoint) -> Attempt<()> {
        let name = &endpoint.names.lifetime_lock;
        if !endpoint.is_valid() {
            return Err(Refused);
        }
        if Claim::exists(endpoint, name) {
            // Do not open the file to ask the kernel: see the module comment.
            return if endpoint.is_valid() {
                Ok(Some(()))
            } else {
                Err(Refused)
            };
        }
        let Some(fd) = sys::open_at(&endpoint.directory, name, libc::O_RDWR)
        else {
            return if sys::errno() == libc::ENOENT {
                Ok(None)
            } else {
                Err(Refused)
            };
        };
        if !is_lock_file(endpoint, name, &fd) {
            return Err(Refused);
        }
        let mut lock = whole_file(libc::F_WRLCK as _);
        let answered = sys::retry_interrupted(|| {
            // SAFETY: the descriptor is live and the request is writable.
            unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETLK, &raw mut lock) }
        });
        if !is_lock_file(endpoint, name, &fd) || !answered {
            return Err(Refused);
        }
        match lock.l_type {
            kind if kind == libc::F_UNLCK as libc::c_short => Ok(None),
            kind if kind == libc::F_RDLCK as libc::c_short
                || kind == libc::F_WRLCK as libc::c_short =>
            {
                Ok(Some(()))
            }
            _ => Err(Refused),
        }
    }

    pub(super) fn is_for(&self, endpoint: &Endpoint) -> bool {
        let name = &endpoint.names.lifetime_lock;
        endpoint.is_valid()
            && self.owner == sys::pid()
            && self.claim.0.names(endpoint, name)
            && is_lock_file(endpoint, name, &self.fd)
            // Taking a lock this process holds changes nothing. It fails if
            // another process has it.
            && set_record_lock(&self.fd, libc::F_WRLCK as _)
    }

    pub(super) fn touch(&self, directory: &OwnedFd) -> Attempt<()> {
        publication::touch_held_file(directory, &self.claim.0.name, &self.fd)
    }
}

impl Drop for LifetimeReservation {
    fn drop(&mut self) {
        set_record_lock(&self.fd, libc::F_UNLCK as _);
    }
}

/// Reports whether a daemon socket exists or a build from before startup-v2
/// is starting a daemon.
pub(super) fn probe_legacy_generation(endpoint: &Endpoint) -> Attempt<()> {
    let name = &endpoint.names.legacy_lock;
    if !endpoint.is_valid() {
        return Err(Refused);
    }
    if let Some(status) =
        sys::stat_at(&endpoint.directory, &endpoint.names.socket)
    {
        return if publication::is_secure_socket(&status) {
            Ok(Some(()))
        } else {
            Err(Refused)
        };
    }
    if sys::errno() != libc::ENOENT {
        return Err(Refused);
    }
    let claimed = Claim::exists(endpoint, name);
    let Some(fd) = sys::open_at(&endpoint.directory, name, libc::O_RDWR) else {
        return if sys::errno() == libc::ENOENT && !claimed {
            Ok(None)
        } else {
            Err(Refused)
        };
    };
    if private_file(&endpoint.directory, name, &fd, 1).is_none() {
        return Err(Refused);
    }
    if claimed {
        let valid = endpoint.is_valid();
        return if sys::close(fd) && valid {
            Ok(Some(()))
        } else {
            Err(Refused)
        };
    }
    if !flock(&fd, lock_operation(true)) {
        let contended = is_contention(sys::errno());
        return if is_lock_file(endpoint, name, &fd) && contended {
            Ok(Some(()))
        } else {
            Err(Refused)
        };
    }
    let unlocked = flock(&fd, libc::LOCK_UN);
    let private = is_lock_file(endpoint, name, &fd);
    if sys::close(fd) && unlocked && private {
        Ok(None)
    } else {
        Err(Refused)
    }
}

/// The two locks a starter holds: startup-v2 exclusively, and a shared claim
/// on the lock that older builds take exclusively.
struct StartupClaims {
    // Released in this order.
    legacy: NamedLock,
    startup: NamedLock,
}

impl StartupClaims {
    fn try_acquire(endpoint: &Endpoint) -> Attempt<Self> {
        let names = &endpoint.names;
        let Some(startup) =
            NamedLock::try_acquire(endpoint, &names.startup_lock, false)?
        else {
            return Ok(None);
        };
        let legacy = NamedLock::try_acquire(endpoint, &names.legacy_lock, true)?;
        Ok(legacy.map(|legacy| Self { legacy, startup }))
    }

    fn are_retained(&self, endpoint: &Endpoint, owner: libc::pid_t) -> bool {
        let names = &endpoint.names;
        self.startup
            .is_retained(endpoint, &names.startup_lock, false, owner)
            && self
                .legacy
                .is_retained(endpoint, &names.legacy_lock, true, owner)
    }
}

/// Serializes daemon startup and stale cleanup for one endpoint.
pub struct StartupLock {
    claims: StartupClaims,
    endpoint: Endpoint,
    owner: libc::pid_t,
    prepared: bool,
}

impl StartupLock {
    pub(super) fn try_acquire(endpoint: &Endpoint) -> Attempt<Self> {
        let Some(claims) = StartupClaims::try_acquire(endpoint)? else {
            return Ok(None);
        };
        let endpoint = endpoint
            .is_valid()
            .then(|| endpoint.duplicate())
            .flatten()
            .filter(Endpoint::is_valid)
            .ok_or(Refused)?;
        Ok(Some(Self {
            claims,
            endpoint,
            owner: sys::pid(),
            prepared: false,
        }))
    }

    fn is_for(&self, endpoint: &Endpoint) -> bool {
        self.endpoint.is_valid()
            && endpoint.is_same_namespace(&self.endpoint)
            && self.claims.are_retained(endpoint, self.owner)
    }

    /// `Some` once no artifact of a dead generation is left, `None` when a
    /// live or unknown one refuses.
    pub(super) fn clean_stale(&self, endpoint: &Endpoint) -> Attempt<()> {
        if !self.is_for(endpoint) {
            return Err(Refused);
        }
        publication::clean_stale(endpoint)
    }

    /// `Some` when a daemon generation is active.
    pub(super) fn probe_generation(&self, endpoint: &Endpoint) -> Attempt<()> {
        if self.prepared {
            return Err(Refused);
        }
        let cleaned = self.clean_stale(endpoint)?;
        Ok(sys::when(cleaned.is_none()))
    }

    pub(super) fn prepare_handoff(&mut self) -> bool {
        self.prepared = self.prepared
            || matches!(self.clean_stale(&self.endpoint), Ok(Some(())));
        self.prepared
    }

    /// True in the process that took the lock, which alone may drop it.
    pub(super) fn is_own(&self) -> bool {
        self.owner == sys::pid()
    }
}

/// A shared claim that keeps older builds from starting while this process
/// takes part in the current generation.
pub struct ParticipantGuard {
    lock: NamedLock,
    owner: libc::pid_t,
}

impl ParticipantGuard {
    pub(super) fn try_join(endpoint: &Endpoint) -> Attempt<Self> {
        let lock =
            NamedLock::try_acquire(endpoint, &endpoint.names.legacy_lock, true)?;
        Ok(lock.map(|lock| Self {
            lock,
            owner: sys::pid(),
        }))
    }

    /// True in the process that joined, which alone may drop the guard.
    pub(super) fn is_own(&self) -> bool {
        self.owner == sys::pid()
    }

    pub(super) fn touch(&self, directory: &OwnedFd) -> Attempt<()> {
        publication::touch_held_file(
            directory,
            &self.lock.claim.0.name,
            &self.lock.fd,
        )
    }
}

/// Standalone CLI work that joins the participant group without a daemon.
pub struct LocalTransition<'a> {
    // Released in this order.
    legacy: NamedLock,
    /// Held until work begins.
    startup: Option<NamedLock>,
    endpoint: &'a Endpoint,
    owner: libc::pid_t,
    sealed: bool,
}

impl<'a> LocalTransition<'a> {
    pub(super) fn try_acquire(endpoint: &'a Endpoint) -> Attempt<Self> {
        let claims = StartupClaims::try_acquire(endpoint)?;
        Ok(claims.map(|StartupClaims { legacy, startup }| Self {
            legacy,
            startup: Some(startup),
            endpoint,
            owner: sys::pid(),
            sealed: false,
        }))
    }

    /// Both claims are still held, so no work has begun.
    fn is_retained(&self, endpoint: &Endpoint) -> bool {
        let names = &endpoint.names;
        self.startup.as_ref().is_some_and(|startup| {
            startup.is_retained(endpoint, &names.startup_lock, false, self.owner)
        }) && self.legacy.is_retained(
            endpoint,
            &names.legacy_lock,
            true,
            self.owner,
        )
    }

    pub(super) fn seal(&mut self) -> Attempt<()> {
        if !self.is_retained(self.endpoint) {
            return Err(Refused);
        }
        if !self.sealed {
            let live = LifetimeReservation::probe(self.endpoint)?;
            let outcome = match live {
                Some(()) => live,
                None => publication::clean_stale(self.endpoint)?,
            };
            self.sealed = outcome.is_some();
        }
        Ok(sys::when(self.sealed))
    }

    pub(super) fn probe_lifetime(&self, endpoint: &Endpoint) -> Attempt<()> {
        if !self.sealed
            || !endpoint.is_same_namespace(self.endpoint)
            || !self.is_retained(endpoint)
        {
            return Err(Refused);
        }
        LifetimeReservation::probe(endpoint)
    }

    pub(super) fn begin_work(&mut self) -> bool {
        if !self.sealed || !self.is_retained(self.endpoint) {
            return false;
        }
        self.startup = None;
        true
    }

    /// True in the process that took the claims, which alone may drop them.
    pub(super) fn is_own(&self) -> bool {
        self.owner == sys::pid()
    }
}
