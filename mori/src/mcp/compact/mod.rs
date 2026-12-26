//! The line and table encoding used by compact MCP responses.
mod ffi;
mod json;
mod table;

use std::borrow::Cow;
use std::fmt::Write;

pub(crate) fn encode(raw: &[u8]) -> Cow<'_, str> {
    match str::from_utf8(raw) {
        Ok(s) if s.starts_with("@bytes:") || s.starts_with("@utf8:") => {
            format!("@utf8:{s}").into()
        }
        Ok(s) => s.into(),
        Err(_) => {
            let mut result = String::from("@bytes:");
            for byte in raw {
                let _ = write!(result, "{byte:02x}");
            }
            result.into()
        }
    }
}

fn numeric(s: &str) -> bool {
    let mut dot = false;
    let mut digit = false;
    for b in s.strip_prefix(['+', '-']).unwrap_or(s).bytes() {
        match b {
            b'0'..=b'9' => digit = true,
            b'.' if !dot => dot = true,
            _ => return false,
        }
    }
    digit
}

fn quoted(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\0'..='\x1f' | '\x7f' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            _ => out.push(c),
        }
    }
    out.push('"');
}

pub(crate) fn text(out: &mut String, raw: &[u8], key: bool) {
    if raw.is_empty() && !key {
        out.push('-');
        return;
    }
    let s = encode(raw);
    if matches!(s.as_ref(), "" | "true" | "false" | "null" | "-")
        || numeric(&s)
        || s.bytes().any(|b| b <= b' ' || b == 127 || b == b'"')
        || key && s.contains([':', '(', ')', '\\'])
    {
        quoted(out, &s);
    } else {
        out.push_str(&s);
    }
}

fn header(out: &mut String, key: &[u8], rows: i32, cols: &[&[u8]]) {
    text(out, key, true);
    let _ = write!(out, ": {rows}  (cols:");
    for col in cols {
        out.push(' ');
        text(out, col, true);
    }
    out.push_str(")\n");
}

#[test]
fn cells_preserve_type_and_byte_identity() {
    for (raw, want) in [
        (&b""[..], "-"),
        (b"-", r#""-""#),
        (b"+.2", r#""+.2""#),
        (b"1e4", "1e4"),
        (b"@bytes:fe", "@utf8:@bytes:fe"),
        (b"\xfe", "@bytes:fe"),
        (b"a\tb", r#""a\u0009b""#),
    ] {
        let mut got = String::new();
        text(&mut got, raw, false);
        assert_eq!(got, want);
    }
}

pub(crate) use ffi::owned;
pub(crate) use json::tree;

pub(crate) use table::Table;
