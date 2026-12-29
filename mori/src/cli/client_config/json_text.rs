//! JSON text as yyjson writes it, so generated entries match the C build
//! byte for byte.

/// Append `value` as a JSON string. Control characters other than the five
/// short escapes become `\u00XX` with uppercase hex; `/` and non-ASCII text
/// are copied.
pub(super) fn push_json_string(out: &mut String, value: &str) {
    out.push('"');
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if control < ' ' => {
                out.push_str(&format!("\\u{:04X}", control as u32));
            }
            other => out.push(other),
        }
    }
    out.push('"');
}

pub(super) fn json_string(value: &str) -> String {
    let mut out = String::new();
    push_json_string(&mut out, value);
    out
}

#[cfg(test)]
mod tests {
    use super::json_string;

    // Expected bytes are what yyjson's writer printed for the same input.
    #[test]
    fn escapes_like_yyjson() {
        assert_eq!(
            json_string("a\"b\\c/d\u{1}\u{1f}\u{7f}\n\t\r\u{8}\u{c} é"),
            "\"a\\\"b\\\\c/d\\u0001\\u001F\u{7f}\\n\\t\\r\\b\\f é\""
        );
    }
}
