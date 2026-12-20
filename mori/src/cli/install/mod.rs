//! The install engine and the install, uninstall and update commands.

// Removed when the entry switches to Rust.
#![allow(dead_code)]

mod activation;
mod args;
mod commands;
mod engine;
mod exit_status;
mod indexes;
mod plan;
mod prompt;
#[cfg(all(test, not(feature = "native-engine-abi")))]
mod test_shims;
mod transaction;
mod windows_path;
