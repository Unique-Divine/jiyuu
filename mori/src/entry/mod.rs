//! Process entry: role start-up, daemon control, signals and allow-root.

#[cfg(feature = "native-engine-abi")]
mod coordination;
#[cfg(feature = "native-engine-abi")]
pub(crate) mod daemon_ctl;
#[cfg(feature = "native-engine-abi")]
mod ffi;
mod frontend;
#[cfg(all(feature = "native-engine-abi", unix))]
mod home;
#[cfg(feature = "native-engine-abi")]
mod hooks;
#[cfg(feature = "native-engine-abi")]
mod identity;
#[cfg(feature = "native-engine-abi")]
mod local_cli;
#[cfg(feature = "native-engine-abi")]
pub(crate) mod mutation;
mod options;
#[cfg(feature = "native-engine-abi")]
pub(crate) mod process;
mod readiness;
#[cfg(feature = "native-engine-abi")]
mod readiness_native;
#[cfg(feature = "native-engine-abi")]
mod roles;
#[cfg(feature = "native-engine-abi")]
mod signals;
#[cfg(feature = "native-engine-abi")]
mod watchdog;
#[cfg(all(feature = "native-engine-abi", windows))]
mod windows_argv;
