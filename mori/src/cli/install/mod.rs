//! The install engine and the install, uninstall and update commands.

// Removed when the entry switches to Rust.
#![allow(dead_code)]

mod activation;
mod args;
mod commands;
mod engine;
mod exit_status;
#[cfg(feature = "native-engine-abi")]
mod ffi;
mod indexes;
mod mori_mcp;
mod plan;
mod prompt;
mod self_path;
#[cfg(all(test, not(feature = "native-engine-abi")))]
mod test_shims;
mod transaction;
#[cfg(feature = "native-engine-abi")]
mod uninstall;
mod windows_path;
