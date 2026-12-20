use std::ffi::CStr;
use std::io::Write;

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct Options<'a> {
    pub path: Option<&'a CStr>,
    pub approve_sensitive: bool,
    pub approve_broad: bool,
    pub list_only: bool,
    pub approve_manifest: bool,
}

pub(super) fn parse<'a>(
    args: impl IntoIterator<Item = &'a CStr>,
    mut err: impl Write,
) -> Option<Options<'a>> {
    let mut options = Options::default();
    for arg in args {
        match arg.to_bytes() {
            b"--approve-sensitive" => options.approve_sensitive = true,
            b"--approve-broad" => options.approve_broad = true,
            b"--list" => options.list_only = true,
            b"--approve-manifest" => options.approve_manifest = true,
            [b'-', ..] => {
                let _ = err.write_all(b"error: unknown option: ");
                let _ = err.write_all(arg.to_bytes());
                let _ = err.write_all(b"\n");
                return None;
            }
            _ if options.path.is_none() => options.path = Some(arg),
            _ => {
                let _ = err.write_all(b"error: only one path may be given\n");
                return None;
            }
        }
    }
    Some(options)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_options_in_any_order() {
        let mut err = Vec::new();
        let result = parse(
            [
                c"path",
                c"--list",
                c"--approve-sensitive",
                c"--approve-broad",
                c"--approve-manifest",
            ],
            &mut err,
        );
        assert_eq!(
            result,
            Some(Options {
                path: Some(c"path"),
                approve_sensitive: true,
                approve_broad: true,
                list_only: true,
                approve_manifest: true,
            })
        );
        assert!(err.is_empty());
    }

    #[test]
    fn rejects_unknown_flags_and_second_path() {
        let mut err = Vec::new();
        assert_eq!(parse([c"--list", c"--bad"], &mut err), None);
        assert_eq!(err, b"error: unknown option: --bad\n");
        err.clear();
        assert_eq!(parse([c"one", c"two"], &mut err), None);
        assert_eq!(err, b"error: only one path may be given\n");
    }
}
