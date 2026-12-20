//! `mori cli <tool>`: arguments, help, execution and progress output.

mod cli_output;
mod progress;
#[cfg(feature = "native-engine-abi")]
mod progress_ffi;
mod query_cli;
#[cfg(feature = "native-engine-abi")]
mod query_ffi;
// The standalone C test runner links the test-seam archive without main.c.
#[cfg(all(
    feature = "native-engine-abi",
    any(feature = "c-backend", not(feature = "native-engine-test-seams"))
))]
pub(crate) mod run;
#[cfg(any(
    test,
    all(
        feature = "native-engine-abi",
        any(feature = "c-backend", not(feature = "native-engine-test-seams"))
    )
))]
mod run_core;
