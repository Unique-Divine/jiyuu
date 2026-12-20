//! Process-level flags for one-shot CLI output.

use std::ffi::{CStr, c_char, c_int};

/// ABI mirror of `cbm_cli_output_flags_t` in `progress_sink.h`.
#[derive(Default)]
#[repr(C)]
pub(super) struct OutputFlags {
    pub(super) quiet_requested: bool,
    pub(super) progress_requested: bool,
    pub(super) verbose_requested: bool,
}

pub(super) const CONFLICT: &[u8] = b"--quiet cannot be combined with --progress or outer --verbose; use --quiet for errors-only stderr, --progress for lifecycle feedback, or --verbose for informational diagnostics";

impl OutputFlags {
    pub(super) fn conflict(&self) -> bool {
        self.quiet_requested
            && (self.progress_requested || self.verbose_requested)
    }
}

pub(super) fn diagnostic_level(
    level: c_int,
    quiet: bool,
    verbose: bool,
) -> c_int {
    if quiet {
        level.max(3)
    } else if verbose {
        level.min(1)
    } else {
        level
    }
}

/// Each non-null slot must reference a live NUL-terminated argument.
pub(super) unsafe fn compact(argv: &mut [*mut c_char]) -> (c_int, OutputFlags) {
    let mut flags = OutputFlags::default();
    let mut before_tool = true;
    let mut output_index = 0;
    for input_index in 0..argv.len() {
        let ptr = argv[input_index];
        // SAFETY: The process supplies NUL-terminated argument strings.
        // A null slot is retained without reading it.
        let argument =
            (!ptr.is_null()).then(|| unsafe { CStr::from_ptr(ptr).to_bytes() });
        match argument {
            Some(b"--quiet") => flags.quiet_requested = true,
            Some(b"--progress") => flags.progress_requested = true,
            // Tools such as index_status own their own --verbose field.
            Some(b"--verbose") if before_tool => flags.verbose_requested = true,
            _ => {
                argv[output_index] = ptr;
                output_index += 1;
                if let Some(argument) = argument {
                    before_tool &= !argument.is_empty() && argument[0] == b'-';
                }
            }
        }
    }
    (output_index as c_int, flags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_tool_verbose_and_compacts_global_controls() {
        let kept = [
            c"index_status".as_ptr().cast_mut(),
            c"--verbose".as_ptr().cast_mut(),
        ];
        let mut argv = [
            c"--verbose".as_ptr().cast_mut(),
            kept[0],
            c"--progress".as_ptr().cast_mut(),
            kept[1],
        ];
        // SAFETY: Every slot points to a static C string.
        let (count, flags) = unsafe { compact(&mut argv) };
        assert_eq!(&argv[..count as usize], &kept);
        assert!(
            flags.progress_requested
                && flags.verbose_requested
                && !flags.quiet_requested
        );
    }

    #[test]
    fn null_is_retained_and_empty_argument_counts_as_the_tool() {
        let kept = [
            std::ptr::null_mut(),
            c"".as_ptr().cast_mut(),
            c"--verbose".as_ptr().cast_mut(),
        ];
        let mut argv =
            [kept[0], kept[1], kept[2], c"--quiet".as_ptr().cast_mut()];
        // SAFETY: Every non-null slot points to a static C string.
        let (count, flags) = unsafe { compact(&mut argv) };
        assert_eq!(&argv[..count as usize], &kept);
        assert!(
            flags.quiet_requested
                && !flags.progress_requested
                && !flags.verbose_requested
        );
    }
}

#[cfg(test)]
mod parity_tests {
    use super::*;

    fn compact_flags(args: &[&CStr]) -> (Vec<String>, OutputFlags) {
        let mut argv: Vec<_> =
            args.iter().map(|a| a.as_ptr().cast_mut()).collect();
        // SAFETY: every argument points to a static C string.
        let (count, flags) = unsafe { compact(&mut argv) };
        let parsed = argv[..count as usize]
            .iter()
            .map(|&arg| {
                // SAFETY: compact retains the same C strings.
                unsafe { CStr::from_ptr(arg) }
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        (parsed, flags)
    }

    #[test]
    fn cli_quiet_is_stripped_before_tool_argument_forwarding() {
        let (args, flags) =
            compact_flags(&[c"search_graph", c"--project", c"demo", c"--quiet"]);
        assert_eq!(args, ["search_graph", "--project", "demo"]);
        let schema = r#"{"properties":{"project":{"type":"string"}}}"#;
        let json = super::super::query_cli::build_args(
            "search_graph",
            Some(schema),
            args[1..].iter().map(String::as_str),
        )
        .unwrap();
        assert_eq!(json, br#"{"project":"demo"}"#);
        assert!(
            flags.quiet_requested
                && !flags.progress_requested
                && !flags.verbose_requested
        );
    }

    #[test]
    fn cli_quiet_rejects_other_outer_output_modes_with_guidance() {
        for args in [
            [c"--quiet", c"--progress", c"search_graph"],
            [c"--quiet", c"--verbose", c"index_status"],
        ] {
            assert!(compact_flags(&args).1.conflict());
        }
        let message = std::str::from_utf8(CONFLICT).unwrap();
        for text in [
            "--quiet",
            "--progress",
            "errors-only",
            "--verbose",
            "informational diagnostics",
        ] {
            assert!(message.contains(text));
        }
        let (args, flags) =
            compact_flags(&[c"--progress", c"--verbose", c"search_graph"]);
        assert_eq!(args, ["search_graph"]);
        assert!(!flags.conflict());
        assert!(
            flags.progress_requested
                && flags.verbose_requested
                && !flags.quiet_requested
        );
    }

    #[test]
    fn cli_quiet_preserves_tool_level_verbose_argument() {
        let (args, flags) =
            compact_flags(&[c"--quiet", c"index_status", c"--verbose"]);
        assert_eq!(args, ["index_status", "--verbose"]);
        assert!(flags.quiet_requested && !flags.verbose_requested);
    }

    #[test]
    fn cli_quiet_suppresses_ordinary_diagnostics_but_preserves_errors() {
        assert_eq!(diagnostic_level(0, true, false), 3);
        assert_eq!(diagnostic_level(4, true, false), 4);
        assert_eq!(diagnostic_level(2, false, true), 1);
        assert_eq!(diagnostic_level(0, false, true), 0);
    }
}
