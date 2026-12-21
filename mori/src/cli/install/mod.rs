//! The install engine and the install, uninstall and update commands.

// Removed when the entry switches to Rust.
#![allow(dead_code)]

mod activation;
mod args;
mod commands;
mod engine;
pub(crate) mod exit_status;
#[cfg(feature = "native-engine-abi")]
mod ffi;
mod indexes;
mod mori_mcp;
mod plan;
mod prompt;
mod self_path;
mod transaction;
#[cfg(feature = "native-engine-abi")]
mod uninstall;
mod update;
// Beside uninstall.rs; it runs only `--help`, which returns before any guard.
#[cfg(all(test, feature = "native-engine-abi"))]
mod uninstall_help_test;
mod windows_path;
