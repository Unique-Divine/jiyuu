//! Daemon-owned application sessions and the thin-client side of their wire.
//!
//! The runtime authenticates a local process and owns its connection. This
//! layer owns what is above it: one MCP session per connection, its workspace
//! context, the shared watches, and the index jobs. One mutex guards all of
//! it (`state`). A thread that holds the mutex can take the watcher's lock and
//! the config store's. It never takes a project lock, which is always acquired
//! and released with the mutex free.

#![cfg_attr(not(feature = "native-engine-abi"), allow(dead_code))]

mod json;
mod state;
mod suspects;
mod wire;

#[cfg(feature = "native-engine-abi")]
mod client;
#[cfg(feature = "native-engine-abi")]
mod index;
#[cfg(feature = "native-engine-abi")]
mod jobs;
#[cfg(feature = "native-engine-abi")]
mod mutations;
#[cfg(feature = "native-engine-abi")]
mod native;
#[cfg(feature = "native-engine-abi")]
mod repair;
#[cfg(feature = "native-engine-abi")]
mod server;
#[cfg(feature = "native-engine-abi")]
mod sessions;
#[cfg(feature = "native-engine-abi")]
mod watches;
