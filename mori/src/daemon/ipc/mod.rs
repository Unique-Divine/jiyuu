//! The authenticated local transport of the daemon: one Unix socket per
//! instance, in a directory only its user can enter.

mod frame;
mod socket_record;

#[cfg(feature = "native-engine-abi")]
mod connection;
#[cfg(feature = "native-engine-abi")]
mod diagnostics;
#[cfg(feature = "native-engine-abi")]
mod endpoint;
#[cfg(feature = "native-engine-abi")]
mod frontend_queue;
#[cfg(feature = "native-engine-abi")]
mod locks;
#[cfg(feature = "native-engine-abi")]
mod native;
#[cfg(feature = "native-engine-abi")]
mod private_dir;
#[cfg(feature = "native-engine-abi")]
mod publication;
#[cfg(feature = "native-engine-test-seams")]
mod seams;
#[cfg(feature = "native-engine-abi")]
mod sys;
#[cfg(test)]
mod tests;

pub use frame::{FRAME_HEADER_SIZE, FrameHeader, FrameKind, MAX_FRAME_PAYLOAD};
pub use socket_record::{
    ANCHOR_NAME_CAPACITY, SOCKET_RECORD_SIZE, SocketRecord, SocketRecordKind,
};

pub const INSTANCE_KEY_SIZE: usize = 16;

/// Checks the endpoint key before it can become part of a socket name.
pub fn valid_instance_key(key: &[u8]) -> bool {
    key.len() == INSTANCE_KEY_SIZE
        && key
            .iter()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}
