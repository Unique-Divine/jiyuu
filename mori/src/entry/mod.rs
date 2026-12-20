//! Process entry: role start-up, daemon control, signals, help and allow-root.

mod allow_root;
#[cfg(feature = "native-engine-abi")]
mod coordination;
#[cfg(feature = "native-engine-abi")]
mod ffi;
mod frontend;
mod help;
#[cfg(feature = "native-engine-abi")]
mod identity;
mod options;
#[cfg(feature = "native-engine-abi")]
mod process;
#[cfg(feature = "native-engine-abi")]
mod signals;
#[cfg(feature = "native-engine-abi")]
mod watchdog;
#[cfg(all(feature = "native-engine-abi", windows))]
mod windows_argv;
