//! Agent client registry, profiles, adapters, config paths, detection and versions.
#![allow(dead_code)] // Removed when the entry switches to Rust.

mod adapters;
mod detection;
mod hook_paths;
mod path_search;
mod profiles;
mod registry;
mod registry_edit;
mod registry_json;
#[cfg(all(test, not(feature = "native-engine-abi")))]
mod test_shims;
mod version;

pub use adapters::*;
pub use detection::*;
pub use hook_paths::*;
pub use profiles::*;
pub use registry::*;
pub use version::*;

mod config_path;
pub(crate) use config_path::ffi as config_path_ffi;
pub use config_path::*;
