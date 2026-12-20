//! Command-line options and errors shared by thin process frontends.

const FAILURE_CAP: usize = (512 + 640 + 1) * 2;

pub(super) fn escape_failure(detail: &[u8]) -> Vec<u8> {
    let mut escaped = Vec::new();
    for &byte in detail {
        if escaped.len() + 2 >= FAILURE_CAP {
            break;
        }
        match byte {
            b'"' | b'\\' => escaped.extend_from_slice(&[b'\\', byte]),
            0..=0x1f => escaped.push(b' '),
            _ => escaped.push(byte),
        }
    }
    escaped
}

pub(super) fn hook_options(
    args: &[&[u8]],
) -> Option<(Option<usize>, Option<usize>)> {
    let mut index = args
        .iter()
        .skip(1)
        .position(|arg| *arg == b"hook-augment")?
        + 2;
    let mut event = None;
    let mut dialect = None;
    while let Some(arg) = args.get(index) {
        let slot = match *arg {
            b"--event" => &mut event,
            b"--dialect" => &mut dialect,
            _ => return None,
        };
        if index + 1 == args.len() {
            return None;
        }
        *slot = Some(index + 1);
        index += 2;
    }
    Some((event, dialect))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_keeps_native_control_and_truncation_rules() {
        assert_eq!(escape_failure(b"a\n\"\\b"), b"a \\\"\\\\b");
        assert_eq!(
            escape_failure(&vec![b'a'; FAILURE_CAP]).len(),
            FAILURE_CAP - 2
        );
    }

    #[test]
    fn hook_options_selects_last_value_and_rejects_missing_values() {
        let args = [
            b"mori".as_slice(),
            b"hook-augment",
            b"--event",
            b"a",
            b"--dialect",
            b"d",
            b"--event",
            b"b",
        ];
        assert_eq!(hook_options(&args), Some((Some(7), Some(5))));
        assert_eq!(hook_options(&args[..7]), None);
        assert_eq!(
            hook_options(&[b"mori", b"hook-augment"]),
            Some((None, None))
        );
    }
}
