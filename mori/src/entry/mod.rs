//! Process entry: role start-up, daemon control, signals, help and allow-root.

mod allow_root;
#[cfg(feature = "native-engine-abi")]
mod ffi;
mod help;
mod options;
