//! The protocol check a client passes when it attaches to the daemon, and the
//! text and log record of a refusal.

#[cfg(feature = "native-engine-abi")]
mod conflict_log;
#[cfg(feature = "native-engine-abi")]
mod native;

/// The one compatibility number. A client and a daemon work together exactly
/// when theirs are equal; release and build may differ.
///
/// Raise it for any change that an older client or daemon would misread: the
/// operations in `runtime.h`, the application payloads in `application.c`, or
/// what a field in either means. The frame header and the HELLO, status, stop
/// and activation layouts must work across versions and never change.
#[cfg(feature = "native-engine-abi")]
pub(crate) const PROTOCOL_VERSION: u32 = 1;

/// Every build of one account meets at the endpoint this names, so the text
/// must never change. The IPC runtime directory isolates accounts.
const RENDEZVOUS_DOMAIN: &[u8] = b"codebase-memory-mcp:coordination-daemon";

/// 64-bit FNV-1a of the rendezvous domain.
pub(crate) fn rendezvous_key() -> u64 {
    RENDEZVOUS_DOMAIN
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |hash: u64, &byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        })
}

/// Reads a file from offset zero until `size` bytes have gone to `sink`. False
/// when the file ends early or cannot be read.
fn read_exactly(
    file: &std::fs::File,
    size: u64,
    mut sink: impl FnMut(&[u8]),
) -> bool {
    use std::os::unix::fs::FileExt;
    // The daemon hashes its own image on threads with a small stack.
    let mut buffer = vec![0; 64 * 1024];
    let mut offset = 0;
    while offset < size {
        let want = buffer.len().min((size - offset) as usize);
        match file.read_at(&mut buffer[..want], offset) {
            Ok(0) => return false,
            Ok(count) => {
                sink(&buffer[..count]);
                offset += count as u64;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
    true
}

/// Why the daemon and a client cannot work together. The numbers are on the
/// wire: a daemon older than the protocol version answers 2 or 3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reason {
    Version = 2,
    Build = 3,
    Protocol = 4,
    CacheRoot = 7,
}

impl Reason {
    fn from_status(status: i32) -> Option<Self> {
        [Self::Version, Self::Build, Self::Protocol, Self::CacheRoot]
            .into_iter()
            .find(|reason| *reason as i32 == status)
    }

    fn name(self) -> &'static str {
        match self {
            Self::Version => "version",
            Self::Build => "build",
            Self::Protocol => "protocol_abi",
            Self::CacheRoot => "cache_root",
        }
    }
}

/// One side of a HELLO. The texts are validated: see [`Peer::valid`].
#[derive(Clone, Copy, Debug, Default)]
struct Peer<'a> {
    version: &'a str,
    build: &'a str,
    /// Empty when unknown.
    cache: &'a str,
    /// Zero when unknown.
    protocol: u32,
}

impl Peer<'_> {
    /// The version reaches a terminal and a log, so it must be printable.
    fn valid(&self) -> bool {
        (1..=63).contains(&self.version.len())
            && self
                .version
                .bytes()
                .all(|byte| (0x20..=0x7e).contains(&byte))
            && fingerprint(self.build)
            && (self.cache.is_empty() || fingerprint(self.cache))
    }
}

/// 64 lowercase hex digits.
fn fingerprint(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Clone, Copy, Debug)]
struct Conflict<'a> {
    reason: Reason,
    active: Peer<'a>,
    requested: Peer<'a>,
}

impl Conflict<'_> {
    fn valid(&self) -> bool {
        self.active.valid()
            && self.requested.valid()
            && (self.reason != Reason::CacheRoot
                || !(self.active.cache.is_empty()
                    || self.requested.cache.is_empty()))
    }

    /// The sentence the user sees.
    fn message(&self) -> Option<String> {
        if !self.valid() {
            return None;
        }
        let Self {
            active, requested, ..
        } = self;
        Some(match self.reason {
            Reason::CacheRoot => format!(
                "CBM could not start because the active account daemon uses a \
                 different cache directory (active cache {}; requested cache \
                 {}). Close all CBM sessions and commands, then retry with one \
                 consistent CBM_CACHE_DIR.",
                active.cache, requested.cache
            ),
            Reason::Protocol => format!(
                "this client (Mori {}, daemon protocol {}) cannot use the \
                 running daemon (Mori {}, daemon protocol {}). Run `mori \
                 daemon stop`, then retry.",
                requested.version,
                requested.protocol,
                active.version,
                active.protocol
            ),
            Reason::Version | Reason::Build => format!(
                "this client (Mori {}, build {}) cannot use the running daemon \
                 (Mori {}, build {}), which only accepts clients of its own \
                 build. Run `mori daemon stop`, then retry.",
                requested.version,
                &requested.build[..12],
                active.version,
                &active.build[..12]
            ),
        })
    }

    /// One NDJSON line of the conflict log.
    fn record(&self, timestamp: i64) -> Option<String> {
        if !self.valid() {
            return None;
        }
        let escape =
            |text: &str| text.replace('\\', "\\\\").replace('"', "\\\"");
        let caches = if self.reason == Reason::CacheRoot {
            format!(
                "\"active_cache\":\"{}\",\"requested_cache\":\"{}\",",
                self.active.cache, self.requested.cache
            )
        } else {
            String::new()
        };
        Some(format!(
            "{{\"event\":\"daemon.version_conflict\",\
             \"timestamp_unix_s\":{timestamp},\"reason\":\"{}\",{caches}\
             \"active_version\":\"{}\",\"active_build\":\"{}\",\
             \"requested_version\":\"{}\",\"requested_build\":\"{}\"}}\n",
            self.reason.name(),
            escape(self.active.version),
            self.active.build,
            escape(self.requested.version),
            self.requested.build,
        ))
    }
}

#[cfg(test)]
mod tests;
