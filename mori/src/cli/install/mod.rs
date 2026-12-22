//! The install engine and the install, uninstall and update commands.

// Removed when the entry switches to Rust.
#![allow(dead_code)]

mod activation;
mod commands;
mod engine;
pub(crate) mod exit_status;
#[cfg(feature = "native-engine-abi")]
mod ffi;
#[cfg(feature = "native-engine-abi")]
pub(crate) use ffi::{install, uninstall, update};
mod indexes;
mod mori_mcp;
mod plan;
mod prompt;
mod self_path;
mod transaction;
#[cfg(feature = "native-engine-abi")]
mod uninstall;
mod update;
mod windows_path;
