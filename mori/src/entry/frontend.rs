//! Command-line options and errors shared by thin process frontends.

use serde::de::{Deserializer, MapAccess, Visitor};
use serde_json::Value;
use std::ffi::CString;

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
    let mut index =
        crate::startup::hook_index(args.iter().skip(1).copied())? + 1;
    let mut event = None;
    let mut dialect = None;
    while let Some(arg) = args.get(index) {
        let slot = match *arg {
            b"--home" if index + 1 < args.len() => {
                index += 2;
                continue;
            }
            value if value.starts_with(b"--home=") => {
                index += 1;
                continue;
            }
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

struct Cwd;
impl<'de> Visitor<'de> for Cwd {
    type Value = Option<String>;

    fn expecting(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str("a hook JSON object")
    }

    fn visit_map<M: MapAccess<'de>>(
        self,
        mut map: M,
    ) -> Result<Self::Value, M::Error> {
        let mut found = false;
        let mut cwd = None;
        while let Some(key) = map.next_key::<String>()? {
            if !found && key == "cwd" {
                found = true;
                if let Value::String(value) = map.next_value()? {
                    cwd = Some(value);
                }
            } else {
                map.next_value::<serde::de::IgnoredAny>()?;
            }
        }
        Ok(cwd)
    }
}

pub(super) fn hook_cwd_text(input: &[u8]) -> Option<CString> {
    let mut deserializer = serde_json::Deserializer::from_slice(input);
    let cwd = deserializer.deserialize_map(Cwd).ok()??;
    deserializer.end().ok()?;
    CString::new(cwd.as_bytes().split(|&byte| byte == 0).next()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cwd_preserves_first_member_and_c_string_boundary() {
        assert_eq!(
            hook_cwd_text(br#"{"cwd":"/one","cwd":"/two"}"#)
                .unwrap()
                .as_c_str(),
            c"/one"
        );
        assert_eq!(
            hook_cwd_text(br#"{"cwd":"/one\u0000two"}"#)
                .unwrap()
                .as_c_str(),
            c"/one"
        );
        assert!(hook_cwd_text(br#"{"cwd":false,"cwd":"/two"}"#).is_none());
        assert!(hook_cwd_text(br#"{"cwd":"/one"}invalid"#).is_none());
    }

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
