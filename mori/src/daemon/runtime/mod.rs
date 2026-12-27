//! The daemon protocol: a client half and a service half that exchange framed
//! messages over the authenticated local socket.
//!
//! `src/daemon/runtime.h` declares the C functions. The build fingerprint of a
//! running process is still C, in `src/daemon/runtime.c`.

// Most of the layouts serve only the FFI halves below.
#[cfg_attr(not(feature = "native-engine-abi"), allow(dead_code))]
mod wire;

#[cfg(feature = "native-engine-abi")]
mod client;
#[cfg(feature = "native-engine-abi")]
pub(crate) mod native;
#[cfg(feature = "native-engine-abi")]
mod seams;
#[cfg(feature = "native-engine-abi")]
mod service;
#[cfg(feature = "native-engine-abi")]
mod worker;
