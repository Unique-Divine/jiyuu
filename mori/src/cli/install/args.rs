#[derive(Debug, PartialEq, Eq)]
pub(super) enum Install<'a> {
    Help,
    Run { dry_run: bool },
    Unknown(&'a [u8]),
}

pub(super) fn install<'a>(args: &[&'a [u8]]) -> Install<'a> {
    let mut dry_run = false;
    for &arg in args {
        match arg {
            b"--dry-run" => dry_run = true,
            b"--help" | b"-h" => return Install::Help,
            b"-y" | b"--yes" | b"-n" | b"--no" => {}
            _ => return Install::Unknown(arg),
        }
    }
    Install::Run { dry_run }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Uninstall<'a> {
    Help,
    Run {
        dry_run: bool,
        delete_indexes: bool,
        bin_dir: Option<&'a [u8]>,
    },
    MissingDirectory,
    Unknown(&'a [u8]),
}

pub(super) fn uninstall<'a>(args: &[&'a [u8]]) -> Uninstall<'a> {
    if args.iter().any(|arg| matches!(*arg, b"--help" | b"-h")) {
        return Uninstall::Help;
    }
    let mut dry_run = false;
    let mut delete_indexes = false;
    let mut bin_dir = None;
    let mut args = args.iter().copied().peekable();
    if args.peek() == Some(&b"uninstall".as_slice()) {
        args.next();
    }
    while let Some(arg) = args.next() {
        match arg {
            b"--dry-run" => dry_run = true,
            b"--delete-indexes" => delete_indexes = true,
            b"-y" | b"--yes" | b"-n" | b"--no" => {}
            b"--dir" => {
                let Some(path) = args.next() else {
                    return Uninstall::MissingDirectory;
                };
                if path.is_empty() || path.starts_with(b"-") {
                    return Uninstall::MissingDirectory;
                }
                bin_dir = Some(path);
            }
            _ => {
                let Some(path) = arg.strip_prefix(b"--dir=") else {
                    return Uninstall::Unknown(arg);
                };
                if path.is_empty() {
                    return Uninstall::MissingDirectory;
                }
                bin_dir = Some(path);
            }
        }
    }
    Uninstall::Run {
        dry_run,
        delete_indexes,
        bin_dir,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_help_respects_argument_order() {
        assert_eq!(install(&[b"-h", b"--bad"]), Install::Help);
        assert_eq!(install(&[b"--bad", b"-h"]), Install::Unknown(b"--bad"));
        assert_eq!(
            install(&[b"-y", b"--dry-run"]),
            Install::Run { dry_run: true }
        );
    }

    #[test]
    fn uninstall_help_wins_over_invalid_options() {
        assert_eq!(uninstall(&[b"--bad", b"-h"]), Uninstall::Help);
        assert_eq!(uninstall(&[b"--dir", b"-y"]), Uninstall::MissingDirectory);
        assert_eq!(uninstall(&[b"--dir="]), Uninstall::MissingDirectory);
        assert_eq!(
            uninstall(&[
                b"uninstall",
                b"--dir",
                b"a",
                b"--dir=b",
                b"-n",
                b"--delete-indexes",
                b"--dry-run"
            ]),
            Uninstall::Run {
                dry_run: true,
                delete_indexes: true,
                bin_dir: Some(b"b")
            }
        );
    }
}
