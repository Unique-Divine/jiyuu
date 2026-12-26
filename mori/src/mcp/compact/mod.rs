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

fn quoted(out: &mut impl Write, raw: &[u8], prefix: &str) -> std::fmt::Result {
    out.write_char('"')?;
    out.write_str(prefix)?;
    for chunk in raw.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '"' | '\\' => {
                    out.write_char('\\')?;
                    out.write_char(c)?;
                }
                '\n' => out.write_str("\\n")?,
                '\r' => out.write_str("\\r")?,
                '\0'..='\x1f' | '\x7f' => write!(out, "\\u{:04x}", c as u32)?,
                _ => out.write_char(c)?,
            }
        }
        for byte in chunk.invalid() {
            write!(out, "\\u00{byte:02x}")?;
        }
    }
    out.write_char('"')
}

fn write_text(out: &mut impl Write, raw: &[u8], key: bool) -> std::fmt::Result {
    if raw.is_empty() && !key {
        return out.write_char('-');
    }
    let Ok(s) = str::from_utf8(raw) else {
        out.write_str("@bytes:")?;
        for byte in raw {
            write!(out, "{byte:02x}")?;
        }
        return Ok(());
    };
    let prefix = if s.starts_with("@bytes:") || s.starts_with("@utf8:") {
        "@utf8:"
    } else {
        ""
    };
    if matches!(s, "" | "true" | "false" | "null" | "-")
        || numeric(s)
        || s.bytes().any(|b| b <= b' ' || b == 127 || b == b'"')
        || key && s.contains([':', '(', ')', '\\'])
    {
        quoted(out, raw, prefix)
    } else {
        out.write_str(prefix)?;
        out.write_str(s)
    }
}

pub(crate) fn text(out: &mut impl Write, raw: &[u8], key: bool) {
    // String writes always succeed. The native buffer records a sticky OOM.
    let _ = write_text(out, raw, key);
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
