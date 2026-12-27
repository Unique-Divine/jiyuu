//! Publication of the daemon's socket, and recovery after a crash.
//!
//! A listener binds a private anchor name, records it as pending, hard-links
//! the anchor to the stable name, records the pair as committed, and removes
//! the pending record last. Each record is written to `<name>.tmp`, synced
//! and hard-linked into place, so a kill between any two steps leaves a state
//! that [`clean_stale`] recognizes. Nothing here unlinks a file whose inode
//! it cannot tie to a record or to the anchor.

use std::ffi::{CStr, CString};
use std::os::fd::{AsRawFd, OwnedFd};

use super::connection;
use super::diagnostics::{listen_failed, reset_listen_failure};
use super::endpoint::{Endpoint, socket_address};
use super::locks::{LifetimeReservation, ParticipantGuard};
use super::private_dir::{
    is_private_file, open_probe, private_file, private_file_at,
};
use super::sys::{self, Attempt, FileId, Level, Refused};
use super::{SOCKET_RECORD_SIZE, SocketRecord, SocketRecordKind};

/// `cbm_daemon_ipc_posix_publication_stage_t` in ipc_internal.h.
#[derive(Clone, Copy)]
#[repr(i32)]
pub(super) enum Stage {
    AnchorDurable = 1,
    PendingDurable = 2,
    StableDurable = 3,
    MarkerDurable = 4,
    PendingRemoved = 5,
    PendingTempSynced = 6,
    PendingRecordLinked = 7,
    MarkerTempSynced = 8,
    MarkerRecordLinked = 9,
}

/// Lets a test stop the process at an exact publication step.
fn reached(stage: Stage) {
    #[cfg(any(
        feature = "native-engine-test-seams",
        all(test, feature = "c-backend")
    ))]
    super::seams::publication_stage(stage);
    #[cfg(not(any(
        feature = "native-engine-test-seams",
        all(test, feature = "c-backend")
    )))]
    let _ = stage;
}

/// A socket inode at one moment. Linking or unlinking a name changes its
/// ctime, so records from before a link are compared by file alone.
#[derive(Clone, Copy, PartialEq, Eq)]
struct SocketIdentity {
    file: FileId,
    ctime_seconds: i64,
    ctime_nanoseconds: u32,
}

fn socket_identity(status: &libc::stat) -> Option<SocketIdentity> {
    let (ctime_seconds, ctime_nanoseconds) = change_time(status)?;
    Some(SocketIdentity {
        file: sys::file_id(status),
        ctime_seconds,
        ctime_nanoseconds,
    })
}

fn change_time(status: &libc::stat) -> Option<(i64, u32)> {
    let nanoseconds = u32::try_from(status.st_ctime_nsec).ok()?;
    (status.st_ctime >= 0 && nanoseconds < 1_000_000_000)
        .then_some((status.st_ctime, nanoseconds))
}

/// A named socket that is safe to connect to or unlink.
struct NamedSocket {
    identity: SocketIdentity,
    links: libc::nlink_t,
}

/// Owner-only, and known by no name but the stable one and the anchor.
pub(super) fn is_secure_socket(status: &libc::stat) -> bool {
    sys::is_kind(status, libc::S_IFSOCK)
        && status.st_uid == sys::euid()
        && matches!(status.st_nlink, 1 | 2)
        && status.st_mode & 0o777 == 0o600
}

fn read_socket(endpoint: &Endpoint, name: &CStr) -> Attempt<NamedSocket> {
    let Some(status) = sys::stat_at(&endpoint.directory, name) else {
        return absent_or_refused();
    };
    if !is_secure_socket(&status) {
        return Err(Refused);
    }
    let identity = socket_identity(&status).ok_or(Refused)?;
    Ok(Some(NamedSocket {
        identity,
        links: status.st_nlink,
    }))
}

fn absent_or_refused<T>() -> Attempt<T> {
    if sys::errno() == libc::ENOENT {
        Ok(None)
    } else {
        Err(Refused)
    }
}

/// The stable socket and its anchor, when they are the two and only names of
/// one inode.
fn linked_pair(
    stable: Option<&NamedSocket>,
    anchor: Option<&NamedSocket>,
) -> Option<SocketIdentity> {
    let (stable, anchor) = (stable?, anchor?);
    (stable.links == 2
        && anchor.links == 2
        && stable.identity == anchor.identity)
        .then_some(anchor.identity)
}

/// Unlinks `name` if it is still this socket with `links` names.
fn unlink_socket(
    endpoint: &Endpoint,
    name: &CStr,
    file: FileId,
    links: libc::nlink_t,
) -> bool {
    sys::stat_at(&endpoint.directory, name).is_some_and(|status| {
        is_secure_socket(&status)
            && status.st_nlink == links
            && socket_identity(&status)
                .is_some_and(|identity| identity.file == file)
    }) && sys::unlink(&endpoint.directory, name)
}

/// Unlinks `name` if it is still this private file with `links` names.
fn unlink_record(
    endpoint: &Endpoint,
    name: &CStr,
    file: FileId,
    links: libc::nlink_t,
) -> bool {
    private_file_at(&endpoint.directory, name, links)
        .is_some_and(|status| sys::file_id(&status) == file)
        && sys::unlink(&endpoint.directory, name)
}

/// Unlinks both names, having read them again just before.
fn unlink_pair(endpoint: &Endpoint, identity: SocketIdentity) -> bool {
    let names = &endpoint.names;
    let (Ok(stable), Ok(anchor)) = (
        read_socket(endpoint, &names.socket),
        read_socket(endpoint, &names.anchor),
    ) else {
        return false;
    };
    linked_pair(stable.as_ref(), anchor.as_ref()) == Some(identity)
        && unlink_socket(endpoint, &names.socket, identity.file, 2)
        && unlink_socket(endpoint, &names.anchor, identity.file, 1)
}

/// A record on disk and the file that holds it.
struct FoundRecord {
    identity: SocketIdentity,
    file: FileId,
}

enum RecordState {
    Absent,
    Valid(FoundRecord),
    /// A private file whose content is not this endpoint's record.
    Unknown,
}

fn read_record(
    endpoint: &Endpoint,
    name: &CStr,
    kind: SocketRecordKind,
    links: libc::nlink_t,
) -> Result<RecordState, Refused> {
    let directory = &endpoint.directory;
    if !endpoint.is_valid() {
        return Err(Refused);
    }
    let Some(fd) = open_probe(directory, name) else {
        return absent_or_refused::<()>().map(|_| RecordState::Absent);
    };
    let before = sys::fstat(&fd)
        .filter(|status| {
            is_private_file(status, links) && sys::acl_is_empty(&fd)
        })
        .ok_or(Refused)?;
    let changed = change_time(&before).ok_or(Refused)?;
    if before.st_size != SOCKET_RECORD_SIZE as libc::off_t {
        let private = private_file(directory, name, &fd, links).is_some()
            && endpoint.is_valid();
        return if sys::close(fd) && private {
            Ok(RecordState::Unknown)
        } else {
            Err(Refused)
        };
    }
    let mut bytes = [0; SOCKET_RECORD_SIZE];
    // The file must be the same, unchanged and still named after the read.
    let stable = read_exact_at_start(&fd, &mut bytes)
        && sys::fstat(&fd).is_some_and(|after| {
            is_private_file(&after, links)
                && after.st_size == before.st_size
                && sys::file_id(&after) == sys::file_id(&before)
                && change_time(&after) == Some(changed)
        })
        && sys::acl_is_empty(&fd)
        && sys::stat_at(directory, name).is_some_and(|by_path| {
            is_private_file(&by_path, links)
                && sys::file_id(&by_path) == sys::file_id(&before)
        })
        && endpoint.is_valid();
    if !sys::close(fd) || !stable {
        return Err(Refused);
    }
    Ok(match decode_record(endpoint, &bytes, kind) {
        Some(identity) => RecordState::Valid(FoundRecord {
            identity,
            file: sys::file_id(&before),
        }),
        None => RecordState::Unknown,
    })
}

fn read_exact_at_start(fd: &OwnedFd, bytes: &mut [u8]) -> bool {
    let mut offset = 0;
    while offset < bytes.len() {
        let rest = &mut bytes[offset..];
        // SAFETY: the descriptor is live and `rest` is writable for its
        // length.
        let count = unsafe {
            libc::pread(
                fd.as_raw_fd(),
                rest.as_mut_ptr().cast(),
                rest.len(),
                offset as libc::off_t,
            )
        };
        match usize::try_from(count) {
            Ok(1..) => offset += count as usize,
            Err(_) if sys::errno() == libc::EINTR => {}
            _ => return false,
        }
    }
    true
}

// The widths of dev_t and ino_t differ between Unix targets.
#[allow(clippy::unnecessary_cast)]
fn decode_record(
    endpoint: &Endpoint,
    bytes: &[u8],
    kind: SocketRecordKind,
) -> Option<SocketIdentity> {
    let record = SocketRecord::decode(bytes, kind)?;
    let file = FileId {
        device: record.device as libc::dev_t,
        inode: record.inode as libc::ino_t,
    };
    (file.device as u64 == record.device
        && file.inode as u64 == record.inode
        && record.anchor_name == endpoint.names.anchor.to_bytes())
    .then_some(SocketIdentity {
        file,
        ctime_seconds: record.ctime_seconds,
        ctime_nanoseconds: record.ctime_nanoseconds,
    })
}

// The widths of dev_t and ino_t differ between Unix targets.
#[allow(clippy::unnecessary_cast)]
fn encode_record(
    endpoint: &Endpoint,
    identity: SocketIdentity,
    kind: SocketRecordKind,
) -> Option<[u8; SOCKET_RECORD_SIZE]> {
    SocketRecord {
        device: identity.file.device as u64,
        inode: identity.file.inode as u64,
        ctime_seconds: identity.ctime_seconds,
        ctime_nanoseconds: identity.ctime_nanoseconds,
        anchor_name: endpoint.names.anchor.to_bytes(),
    }
    .encode(kind)
}

fn temp_name(record_name: &CStr) -> CString {
    // The instance key bounds every record name far below the name limit.
    CString::new([record_name.to_bytes(), b".tmp"].concat()).unwrap_or_default()
}

/// The step that stopped a record from being published. An errno of 0 means
/// a check refused. An empty name means the runtime directory.
struct PublishFailure {
    errno: libc::c_int,
    name: CString,
}

fn publish_failure(errno: libc::c_int, name: &CStr) -> PublishFailure {
    PublishFailure {
        errno,
        name: name.to_owned(),
    }
}

fn write_record(fd: &OwnedFd, bytes: &[u8]) -> bool {
    #[cfg(any(
        feature = "native-engine-test-seams",
        all(test, feature = "c-backend")
    ))]
    if super::seams::record_write_fails() {
        return false;
    }
    let mut rest = bytes;
    while !rest.is_empty() {
        // SAFETY: the descriptor is live and `rest` is readable for its
        // length.
        let count = unsafe {
            libc::write(fd.as_raw_fd(), rest.as_ptr().cast(), rest.len())
        };
        match usize::try_from(count) {
            Ok(count @ 1..) => rest = &rest[count..],
            Err(_) if sys::errno() == libc::EINTR => {}
            _ => return false,
        }
    }
    true
}

/// Publishes one record under a name that must be free, and returns the file
/// that holds it. A failure removes what this call created.
fn publish_record(
    endpoint: &Endpoint,
    name: &CStr,
    kind: SocketRecordKind,
    identity: SocketIdentity,
) -> Result<FileId, PublishFailure> {
    let directory = &endpoint.directory;
    if !endpoint.is_valid() {
        return Err(publish_failure(0, c""));
    }
    if sys::stat_at(directory, name).is_some() {
        return Err(publish_failure(libc::EEXIST, name));
    }
    if sys::errno() != libc::ENOENT {
        return Err(publish_failure(sys::errno(), name));
    }
    let bytes = encode_record(endpoint, identity, kind)
        .ok_or_else(|| publish_failure(0, name))?;
    let temp = temp_name(name);
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NONBLOCK;
    let fd = sys::open_at(directory, &temp, flags)
        .ok_or_else(|| publish_failure(sys::errno(), &temp))?;

    let mut published = Published {
        file: None,
        temp_exists: true,
        linked: false,
    };
    let mut result =
        link_record(endpoint, name, &temp, kind, &fd, &bytes, &mut published);
    sys::clear_errno();
    if !sys::close(fd) && result.is_ok() {
        result = Err(publish_failure(sys::errno(), &temp));
    }
    let result =
        result.and_then(|file| match read_record(endpoint, name, kind, 1) {
            Ok(RecordState::Valid(found))
                if found.identity == identity && found.file == file =>
            {
                Ok(file)
            }
            _ => Err(publish_failure(0, name)),
        });
    if let (Err(_), Some(file)) = (&result, published.file) {
        if published.linked {
            let links = if published.temp_exists { 2 } else { 1 };
            unlink_record(endpoint, name, file, links);
        }
        if published.temp_exists {
            unlink_record(endpoint, &temp, file, 1);
        }
    }
    if result.is_err() {
        sys::sync_directory(directory);
    }
    result
}

/// What a failed publication has to take back.
struct Published {
    file: Option<FileId>,
    temp_exists: bool,
    linked: bool,
}

fn link_record(
    endpoint: &Endpoint,
    name: &CStr,
    temp: &CStr,
    kind: SocketRecordKind,
    fd: &OwnedFd,
    bytes: &[u8],
    published: &mut Published,
) -> Result<FileId, PublishFailure> {
    let directory = &endpoint.directory;
    let (synced, linked) = match kind {
        SocketRecordKind::Pending => {
            (Stage::PendingTempSynced, Stage::PendingRecordLinked)
        }
        SocketRecordKind::Committed => {
            (Stage::MarkerTempSynced, Stage::MarkerRecordLinked)
        }
    };
    sys::clear_errno();
    let mut own_temp = || {
        let status = private_file(directory, temp, fd, 1)?;
        published.file = Some(sys::file_id(&status));
        Some(status)
    };
    let written = sys::chmod(fd, 0o600)
        && own_temp().is_some()
        && write_record(fd, bytes)
        && sys::sync_file(fd)
        && own_temp().is_some_and(|status| {
            status.st_size == SOCKET_RECORD_SIZE as libc::off_t
        })
        && endpoint.is_valid();
    let file = published
        .file
        .filter(|_| written)
        .ok_or_else(|| publish_failure(sys::errno(), temp))?;
    reached(synced);

    sys::clear_errno();
    if !sys::link(directory, temp, name) {
        return Err(publish_failure(sys::errno(), name));
    }
    published.linked = true;
    reached(linked);

    sys::clear_errno();
    if !unlink_record(endpoint, temp, file, 2) {
        return Err(publish_failure(sys::errno(), temp));
    }
    published.temp_exists = false;
    sys::clear_errno();
    if !sys::sync_directory(directory) {
        return Err(publish_failure(sys::errno(), c""));
    }
    Ok(file)
}

/// The record file or its temp, private and with one name or both.
fn read_artifact(
    endpoint: &Endpoint,
    name: &CStr,
) -> Attempt<(FileId, libc::nlink_t)> {
    if !endpoint.is_valid() {
        return Err(Refused);
    }
    let Some(status) = sys::stat_at(&endpoint.directory, name) else {
        return absent_or_refused();
    };
    let links = status.st_nlink;
    if !matches!(links, 1 | 2) || !is_private_file(&status, links) {
        return Err(Refused);
    }
    let file = sys::file_id(&status);
    private_file_at(&endpoint.directory, name, links)
        .filter(|by_handle| sys::file_id(by_handle) == file)
        .ok_or(Refused)?;
    Ok(Some((file, links)))
}

/// Removes the temp name of an interrupted record publication. `None` keeps
/// an artifact that does not match the publication protocol, which then
/// blocks startup.
fn recover_record(
    endpoint: &Endpoint,
    name: &CStr,
    kind: SocketRecordKind,
) -> Attempt<()> {
    let temp = temp_name(name);
    // Check both before acting on either.
    let record = read_artifact(endpoint, name);
    let temporary = read_artifact(endpoint, &temp);
    let (record, temporary) = (record?, temporary?);
    let Some((temp_file, temp_links)) = temporary else {
        return Ok(sys::when(record.is_none_or(|(_, links)| links == 1)));
    };
    let (source, links) = match record {
        None if temp_links == 1 => (temp.as_c_str(), 1),
        Some(found) if found == (temp_file, 2) && temp_links == 2 => (name, 2),
        _ => return Ok(None),
    };
    let RecordState::Valid(found) = read_record(endpoint, source, kind, links)?
    else {
        return Ok(None);
    };
    if links == 2 && found.file != temp_file {
        return Ok(None);
    }
    if !is_corroborated(endpoint, kind, found.identity)? {
        return Ok(None);
    }
    if unlink_record(endpoint, &temp, found.file, links)
        && sys::sync_directory(&endpoint.directory)
    {
        Ok(Some(()))
    } else {
        Err(Refused)
    }
}

/// Whether the sockets on disk are at the step where this record is written.
fn is_corroborated(
    endpoint: &Endpoint,
    kind: SocketRecordKind,
    identity: SocketIdentity,
) -> Result<bool, Refused> {
    let stable = read_socket(endpoint, &endpoint.names.socket);
    let anchor = read_socket(endpoint, &endpoint.names.anchor);
    let (stable, anchor) = (stable?, anchor?);
    Ok(match kind {
        SocketRecordKind::Pending => {
            stable.is_none()
                && anchor.is_some_and(|anchor| {
                    anchor.links == 1 && anchor.identity == identity
                })
        }
        SocketRecordKind::Committed => {
            linked_pair(stable.as_ref(), anchor.as_ref()) == Some(identity)
        }
    })
}

/// Removes the artifacts of a dead generation. `Some` means the stable name
/// is free, `None` that a live, older or unknown socket keeps it. The caller
/// holds the startup lock, which excludes other starters.
pub(super) fn clean_stale(endpoint: &Endpoint) -> Attempt<()> {
    // A caller that already owns a reservation may be about to publish.
    let Some(_reservation) = LifetimeReservation::try_acquire(endpoint)? else {
        return Ok(None);
    };
    let names = &endpoint.names;
    let directory = &endpoint.directory;
    let pending =
        recover_record(endpoint, &names.pending, SocketRecordKind::Pending);
    let marker =
        recover_record(endpoint, &names.identity, SocketRecordKind::Committed);
    if pending?.is_none() | marker?.is_none() {
        return Ok(None);
    }

    let marker =
        read_record(endpoint, &names.identity, SocketRecordKind::Committed, 1);
    let pending =
        read_record(endpoint, &names.pending, SocketRecordKind::Pending, 1);
    let stable = read_socket(endpoint, &names.socket);
    let anchor = read_socket(endpoint, &names.anchor);
    let (marker, pending) = (marker?, pending?);
    let (stable, anchor) = (stable?, anchor?);
    let stable_is_free = sys::when(stable.is_none());
    let pair = linked_pair(stable.as_ref(), anchor.as_ref());
    let removed = |done: bool| {
        if done && sys::sync_directory(directory) {
            Ok(())
        } else {
            Err(Refused)
        }
    };

    let (marker, pending) = match (marker, pending) {
        (RecordState::Unknown, _) | (_, RecordState::Unknown) => {
            return Ok(None);
        }
        (RecordState::Valid(marker), RecordState::Valid(pending)) => {
            if marker.identity.file != pending.identity.file {
                return Ok(None);
            }
            (Some(marker), Some(pending))
        }
        (RecordState::Valid(marker), RecordState::Absent) => {
            (Some(marker), None)
        }
        (RecordState::Absent, RecordState::Valid(pending)) => {
            (None, Some(pending))
        }
        (RecordState::Absent, RecordState::Absent) => (None, None),
    };

    // A pending record completes the commit only while both names still are
    // its anchor's inode. It never justifies deleting the stable name alone.
    let marker = match (marker, &pending, pair) {
        (None, Some(pending), Some(identity))
            if pending.identity.file == identity.file =>
        {
            let kind = SocketRecordKind::Committed;
            let file = publish_record(endpoint, &names.identity, kind, identity)
                .map_err(|_| Refused)?;
            Some(FoundRecord { identity, file })
        }
        (marker, ..) => marker,
    };

    if let Some(marker) = marker {
        let owned = marker.identity.file;
        let is_ours = |socket: &Option<NamedSocket>| {
            socket
                .as_ref()
                .is_some_and(|socket| socket.identity.file == owned)
        };
        let mut stable_is_free = stable_is_free;
        if is_ours(&stable) && is_ours(&anchor) {
            if pair != Some(marker.identity)
                || !unlink_pair(endpoint, marker.identity)
            {
                return Err(Refused);
            }
            stable_is_free = Some(());
        } else if let Some(anchor) = &anchor {
            // Another process may have replaced the stable socket. Keep that
            // one and collect only what the anchor proves is ours.
            if anchor.identity.file != owned
                || anchor.links != 1
                || !unlink_socket(endpoint, &names.anchor, owned, 1)
            {
                return Err(Refused);
            }
        }
        removed(
            unlink_record(endpoint, &names.identity, marker.file, 1)
                && pending.is_none_or(|pending| {
                    unlink_record(endpoint, &names.pending, pending.file, 1)
                }),
        )?;
        return Ok(stable_is_free);
    }

    if let Some(pending) = pending {
        let owned = pending.identity.file;
        if let Some(anchor) = &anchor
            && (anchor.identity.file != owned
                || anchor.links != 1
                || !unlink_socket(endpoint, &names.anchor, owned, 1))
        {
            return Err(Refused);
        }
        removed(unlink_record(endpoint, &names.pending, pending.file, 1))?;
        return Ok(stable_is_free);
    }

    // No record. The exact two-name, two-link shape is proof enough: nothing
    // else can have the anchor's name without being the same inode.
    if let Some(identity) = pair {
        removed(unlink_pair(endpoint, identity))?;
        return Ok(Some(()));
    }
    // A lone anchor is a kill between bind and the pending record. It says
    // nothing about a different stable socket, so keep both in that case.
    if let (Some(anchor), None) = (&anchor, &stable) {
        removed(
            anchor.links == 1
                && unlink_socket(
                    endpoint,
                    &names.anchor,
                    anchor.identity.file,
                    1,
                ),
        )?;
    }
    Ok(stable_is_free)
}

/// The socket a daemon accepts on. [`Listener::close`] removes it.
pub struct Listener {
    pub(super) fd: OwnedFd,
    endpoint: Endpoint,
    /// The socket as published, and the committed record's file.
    published: Option<(SocketIdentity, FileId)>,
    owner: libc::pid_t,
    reservation: Option<Box<LifetimeReservation>>,
    /// Held here only by a test's convenience listener. The daemon host keeps
    /// its own guard beside the listener.
    pub(super) participant: Option<ParticipantGuard>,
}

/// Publishes the endpoint's socket. The reservation moves into the listener
/// on success and stays with the caller on failure.
///
/// This never connects to, classifies or removes what is already there.
/// [`clean_stale`] does that earlier, under the startup lock.
pub(super) fn listen(
    endpoint: Option<&Endpoint>,
    reservation: &mut Option<Box<LifetimeReservation>>,
) -> Option<Listener> {
    reset_listen_failure();
    let runtime_dir = endpoint.map(|endpoint| endpoint.runtime_dir.as_c_str());
    let Some(endpoint) = endpoint.filter(|endpoint| {
        reservation
            .as_ref()
            .is_some_and(|reservation| reservation.is_for(endpoint))
    }) else {
        listen_failed(runtime_dir, c"reservation_validation", 0, None);
        return None;
    };
    let failed = |stage, errno, name| {
        listen_failed(runtime_dir, stage, errno, name);
        None
    };
    let names = &endpoint.names;
    let (identity_temp, pending_temp) =
        (temp_name(&names.identity), temp_name(&names.pending));
    for name in [
        &names.socket,
        &names.anchor,
        &names.identity,
        &names.pending,
        &identity_temp,
        &pending_temp,
    ] {
        let errno = match sys::stat_at(&endpoint.directory, name) {
            Some(_) => libc::EEXIST,
            None => sys::errno(),
        };
        if errno != libc::ENOENT {
            return failed(c"namespace_validation", errno, Some(name));
        }
    }
    if !endpoint.is_valid() {
        return failed(c"namespace_validation", 0, Some(c""));
    }

    let Some(fd) = connection::new_socket() else {
        return failed(c"socket_creation", sys::errno(), None);
    };
    let Some(own_endpoint) = endpoint.duplicate() else {
        return failed(c"listener_initialization", sys::errno(), None);
    };
    let mut listener = Listener {
        fd,
        endpoint: own_endpoint,
        published: None,
        owner: sys::pid(),
        reservation: None,
        participant: None,
    };
    if listener.publish().is_none() {
        listener.close();
        return None;
    }
    listener.reservation = reservation.take();
    Some(listener)
}

impl Listener {
    /// Runs every publication step, logging the one that failed and undoing
    /// those before it.
    fn publish(&mut self) -> Option<()> {
        let endpoint = &self.endpoint;
        let names = &endpoint.names;
        let failed = |stage, errno, name: &CStr| {
            listen_failed(Some(&endpoint.runtime_dir), stage, errno, Some(name));
        };

        let anchor = bind_anchor(endpoint, &self.fd)?;
        reached(Stage::AnchorDurable);

        let kind = SocketRecordKind::Pending;
        let pending = publish_record(endpoint, &names.pending, kind, anchor)
            .map_err(|failure| {
                failed(c"pending_publication", failure.errno, &failure.name);
                abort(endpoint, anchor.file, None, None);
            })
            .ok()?;
        reached(Stage::PendingDurable);

        sys::clear_errno();
        let linked =
            sys::link(&endpoint.directory, &names.anchor, &names.socket)
                && sys::sync_directory(&endpoint.directory);
        let errno = if linked { 0 } else { sys::errno() };
        let committed = linked
            .then(|| {
                let stable = read_socket(endpoint, &names.socket).ok()?;
                let anchor = read_socket(endpoint, &names.anchor).ok()?;
                linked_pair(stable.as_ref(), anchor.as_ref())
            })
            .flatten()
            .filter(|committed| committed.file == anchor.file);
        let Some(committed) = committed else {
            failed(c"stable_publication", errno, &names.socket);
            abort(endpoint, anchor.file, Some(pending), None);
            return None;
        };
        reached(Stage::StableDurable);

        let kind = SocketRecordKind::Committed;
        let marker = publish_record(endpoint, &names.identity, kind, committed)
            .map_err(|failure| {
                failed(c"marker_publication", failure.errno, &failure.name);
                abort(endpoint, committed.file, Some(pending), None);
            })
            .ok()?;
        self.published = Some((committed, marker));
        reached(Stage::MarkerDurable);

        sys::clear_errno();
        if !unlink_record(endpoint, &names.pending, pending, 1)
            || !sys::sync_directory(&endpoint.directory)
        {
            failed(c"pending_removal", sys::errno(), &names.pending);
            abort(endpoint, committed.file, Some(pending), Some(marker));
            return None;
        }
        reached(Stage::PendingRemoved);
        Some(())
    }

    /// Stops accepting, removes the socket, and only then lets another
    /// generation start.
    pub(super) fn close(self) {
        let Self {
            fd,
            endpoint,
            published,
            owner,
            reservation,
            participant,
        } = self;
        drop(fd);
        if owner == sys::pid()
            && let Some((socket, marker)) = published
        {
            let _kept = remove_artifacts(&endpoint, socket, marker);
        }
        drop(endpoint);
        drop(reservation);
        if let Some(guard) = participant {
            if !guard.is_own() {
                fail_stop(c"participant_guard_cleanup");
            }
            drop(guard);
        }
    }

    pub(super) fn is_own(&self) -> bool {
        self.owner == sys::pid()
    }

    /// Refreshes every file an age-based temp cleaner could remove. `None`
    /// means a path no longer names this listener's file.
    pub(super) fn touch(
        &self,
        external_guard: Option<&ParticipantGuard>,
    ) -> Attempt<()> {
        let (Some(reservation), Some((_, marker)), true) =
            (&self.reservation, self.published, self.is_own())
        else {
            return Ok(None);
        };
        let directory = &self.endpoint.directory;
        let mut results = vec![reservation.touch(directory)];
        for guard in [self.participant.as_ref(), external_guard] {
            results.extend(guard.map(|guard| guard.touch(directory)));
        }
        results.push(touch_marker(
            directory,
            &self.endpoint.names.identity,
            marker,
        ));
        // A proven loss outranks a failure that may pass.
        if results.contains(&Ok(None)) {
            Ok(None)
        } else {
            results.into_iter().collect::<Result<Vec<_>, _>>()?;
            Ok(Some(()))
        }
    }
}

/// Binds the private anchor name and starts listening on it.
fn bind_anchor(endpoint: &Endpoint, fd: &OwnedFd) -> Option<SocketIdentity> {
    let anchor = &endpoint.names.anchor;
    let directory = &endpoint.directory;
    let failed = |stage, errno| {
        listen_failed(Some(&endpoint.runtime_dir), stage, errno, Some(anchor));
        None
    };
    let Some((address, length)) = socket_address(&endpoint.anchor_address)
    else {
        return failed(c"socket_address", libc::ENAMETOOLONG);
    };
    // SAFETY: the descriptor is live and the address has the length given.
    let bound = unsafe {
        libc::bind(fd.as_raw_fd(), (&raw const address).cast(), length) == 0
    };
    if !bound {
        return failed(c"socket_bind", sys::errno());
    }

    sys::clear_errno();
    let bound = sys::stat_at(directory, anchor).filter(|status| {
        sys::is_kind(status, libc::S_IFSOCK) && status.st_uid == sys::euid()
    });
    let secured = bound.and_then(|bound| {
        let is_secure = || {
            sys::stat_at(directory, anchor).filter(|status| {
                is_secure_socket(status)
                    && status.st_nlink == 1
                    && sys::file_id(status) == sys::file_id(&bound)
            })
        };
        // The umask decides the mode bind created the socket with.
        // SAFETY: the descriptors are live and the name is NUL-terminated.
        let private = unsafe {
            libc::fchmodat(directory.as_raw_fd(), anchor.as_ptr(), 0o600, 0) == 0
        };
        if !private || is_secure().is_none() {
            return None;
        }
        // SAFETY: the descriptor is a bound socket.
        if unsafe { libc::listen(fd.as_raw_fd(), 32) } != 0 {
            return None;
        }
        let identity = socket_identity(&is_secure()?)?;
        sys::sync_directory(directory).then_some(identity)
    });
    if secured.is_some() {
        return secured;
    }
    let errno = sys::errno();
    if let Some(bound) = bound {
        let still_ours = sys::stat_at(directory, anchor).is_some_and(|status| {
            sys::is_kind(&status, libc::S_IFSOCK)
                && status.st_uid == sys::euid()
                && sys::file_id(&status) == sys::file_id(&bound)
        });
        if still_ours {
            sys::unlink(directory, anchor);
        }
    }
    failed(c"socket_security", errno)
}

/// Takes back a publication that failed part way.
fn abort(
    endpoint: &Endpoint,
    file: FileId,
    pending: Option<FileId>,
    marker: Option<FileId>,
) {
    let names = &endpoint.names;
    let stable = read_socket(endpoint, &names.socket).ok().flatten();
    let anchor = read_socket(endpoint, &names.anchor).ok().flatten();
    let has_links = |socket: &Option<NamedSocket>, links| {
        socket.as_ref().is_some_and(|socket| {
            socket.identity.file == file && socket.links == links
        })
    };
    let anchor_is_last = has_links(&anchor, 1)
        || (has_links(&anchor, 2)
            && has_links(&stable, 2)
            && unlink_socket(endpoint, &names.socket, file, 2));
    if anchor_is_last {
        unlink_socket(endpoint, &names.anchor, file, 1);
    }
    if let Some(marker) = marker {
        unlink_record(endpoint, &names.identity, marker, 1);
    }
    if let Some(pending) = pending {
        unlink_record(endpoint, &names.pending, pending, 1);
    }
    sys::sync_directory(&endpoint.directory);
}

/// Removes the published artifacts that still are this listener's. Anything
/// replaced since then is kept, and so are the names not yet reached.
fn remove_artifacts(
    endpoint: &Endpoint,
    socket: SocketIdentity,
    marker_file: FileId,
) -> Option<()> {
    let names = &endpoint.names;
    let kind = SocketRecordKind::Committed;
    match read_record(endpoint, &names.identity, kind, 1) {
        Ok(RecordState::Valid(marker))
            if marker.file == marker_file && marker.identity == socket => {}
        _ => return None,
    }
    let kind = SocketRecordKind::Pending;
    let pending = match read_record(endpoint, &names.pending, kind, 1) {
        Ok(RecordState::Absent) => None,
        Ok(RecordState::Valid(pending))
            if pending.identity.file == socket.file =>
        {
            Some(pending)
        }
        _ => return None,
    };

    let stable = read_socket(endpoint, &names.socket).ok()?;
    let anchor = read_socket(endpoint, &names.anchor).ok()?;
    let is_ours = |found: &NamedSocket| found.identity.file == socket.file;
    let unlinked = match &anchor {
        Some(own) if is_ours(own) && stable.as_ref().is_some_and(is_ours) => {
            linked_pair(stable.as_ref(), anchor.as_ref()) == Some(socket)
                && unlink_socket(endpoint, &names.socket, socket.file, 2)
                && unlink_socket(endpoint, &names.anchor, socket.file, 1)
        }
        Some(anchor) => {
            is_ours(anchor)
                && anchor.links == 1
                && unlink_socket(endpoint, &names.anchor, socket.file, 1)
        }
        None => true,
    };
    let removed = unlinked
        && unlink_record(endpoint, &names.identity, marker_file, 1)
        && pending.is_none_or(|pending| {
            unlink_record(endpoint, &names.pending, pending.file, 1)
        });
    removed.then(|| {
        sys::sync_directory(&endpoint.directory);
    })
}

/// Ends the process when a claim that belongs to another process would have
/// to be given up to go on.
fn fail_stop(component: &CStr) -> ! {
    sys::log(
        Level::Error,
        c"daemon.forced_shutdown",
        &[
            (c"component", component),
            (c"action", c"coordination_cleanup"),
        ],
    );
    // SAFETY: a null stream flushes every output stream. _exit skips the exit
    // handlers of a process that may be a forked copy.
    unsafe {
        libc::fflush(std::ptr::null_mut());
        libc::_exit(libc::EXIT_FAILURE)
    }
}

/// Whether `name` still names this regular file. `None` is proof that it does
/// not. Any other lookup failure, such as EIO, proves nothing.
fn names_file(directory: &OwnedFd, name: &CStr, file: FileId) -> Attempt<()> {
    match sys::stat_at(directory, name) {
        Some(status) => Ok(sys::when(
            sys::is_kind(&status, libc::S_IFREG)
                && sys::file_id(&status) == file,
        )),
        None => absent_or_refused(),
    }
}

fn refresh(fd: &OwnedFd) -> Attempt<()> {
    if sys::refresh_times(fd) {
        Ok(Some(()))
    } else {
        Err(Refused)
    }
}

/// Refreshes a held file after proving that its path still names it.
/// Refreshing by path would keep a replacement fresh and hide the loss
/// (#2178).
pub(super) fn touch_held_file(
    directory: &OwnedFd,
    name: &CStr,
    fd: &OwnedFd,
) -> Attempt<()> {
    let status = sys::fstat(fd).ok_or(Refused)?;
    if status.st_nlink == 0
        || names_file(directory, name, sys::file_id(&status))?.is_none()
    {
        return Ok(None);
    }
    refresh(fd)
}

/// Refreshes the committed record, which is not held open. Failing to open it
/// after the path check says nothing about the file.
fn touch_marker(directory: &OwnedFd, name: &CStr, file: FileId) -> Attempt<()> {
    if names_file(directory, name, file)?.is_none() {
        return Ok(None);
    }
    let Some(fd) = open_probe(directory, name) else {
        return absent_or_refused();
    };
    let status = sys::fstat(&fd).ok_or(Refused)?;
    if sys::file_id(&status) != file {
        return Ok(None);
    }
    refresh(&fd)
}
