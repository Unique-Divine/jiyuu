use std::ffi::c_long;

// Match strtol: whitespace and signs are accepted, overflow saturates, and
// without a digit the end pointer stays at the original input.
fn decimal_prefix(input: &[u8]) -> (c_long, &[u8]) {
    let whitespace = input
        .iter()
        .take_while(|&&byte| matches!(byte, b' ' | b'\t'..=b'\r'))
        .count();
    let trimmed = &input[whitespace..];
    let (negative, digits) = match trimmed {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, trimmed),
    };
    let count = digits.iter().take_while(|b| b.is_ascii_digit()).count();
    if count == 0 {
        return (0, input);
    }
    let value = digits[..count].iter().fold(0i128, |value, digit| {
        value
            .saturating_mul(10)
            .saturating_add(i128::from(digit - b'0'))
    });
    let value = if negative { -value } else { value };
    (
        value.clamp(c_long::MIN.into(), c_long::MAX.into()) as c_long,
        &digits[count..],
    )
}

pub(super) fn startup_timeout(input: &[u8]) -> u32 {
    let (value, remaining) = decimal_prefix(input);
    if value <= 0 || !remaining.is_empty() {
        30000
    } else {
        value.clamp(1000, 600000) as u32
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct UiFlags {
    pub enabled: Option<bool>,
    pub port: Option<i32>,
    pub explicitly_enabled: bool,
}

pub(super) fn ui_flags<'a>(args: impl IntoIterator<Item = &'a [u8]>) -> UiFlags {
    let mut flags = UiFlags::default();
    for arg in args {
        if let Some(value) = arg.strip_prefix(b"--ui=") {
            let enabled = value == b"true";
            flags.enabled = Some(enabled);
            flags.explicitly_enabled |= enabled;
        }
        if let Some(value) = arg.strip_prefix(b"--port=") {
            let (port, remaining) = decimal_prefix(value);
            if remaining.is_empty() && (1..65536).contains(&port) {
                flags.port = Some(port as std::ffi::c_int);
            }
        }
    }
    flags
}

fn semver_triple(input: &[u8]) -> Option<[c_long; 3]> {
    if input.is_empty() {
        return None;
    }
    let (major, remaining) = decimal_prefix(input);
    let (minor, remaining) = decimal_prefix(remaining.strip_prefix(b".")?);
    let (patch, remaining) = decimal_prefix(remaining.strip_prefix(b".")?);
    remaining.is_empty().then_some([major, minor, patch])
}

pub(super) fn semver_newer(candidate: &[u8], active: &[u8]) -> bool {
    match (semver_triple(candidate), semver_triple(active)) {
        (Some(candidate), Some(active)) => candidate > active,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_timeout_matches_bounds_and_strtol() {
        for (input, expected) in [
            (b"".as_slice(), 30000),
            (b"-1", 30000),
            (b"1 ", 30000),
            (b"  +1", 1000),
            (b"30123", 30123),
            (b"999999999999999999999", 600000),
        ] {
            assert_eq!(startup_timeout(input), expected);
        }
    }

    #[test]
    fn ui_last_valid_value_wins_and_explicit_enable_sticks() {
        let flags = ui_flags([
            b"--port=+5".as_slice(),
            b"--port=0",
            b"--port=65536",
            b"--ui=true",
            b"--ui=FALSE",
        ]);
        assert_eq!(
            flags,
            UiFlags {
                enabled: Some(false),
                port: Some(5),
                explicitly_enabled: true
            }
        );
    }

    #[test]
    fn compares_numeric_triples_and_keeps_empty_components() {
        assert!(semver_newer(b"1.10.2", b"1.9.99"));
        assert!(!semver_newer(b"2.0.0-rc", b"1.0.0"));
        assert!(!semver_newer(b"1.0.0", b"1.0.0"));
        assert!(semver_newer(b"2..", b"1.9.9"));
    }
}
