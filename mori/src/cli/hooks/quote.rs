//! Shell, PowerShell and batch quoting of one word.
//!
//! `out_size` is the size of the C output buffer, terminator included. The
//! C failed when the quoted word did not fit, and callers depend on that to
//! reject overlong paths.

use super::{HookError, HookResult};

fn printable(byte: u8) -> HookResult<u8> {
    if byte < 0x20 || byte == 0x7f {
        return Err(HookError);
    }
    Ok(byte)
}

fn text(bytes: Vec<u8>) -> HookResult<String> {
    // Only ASCII is inserted between the bytes of a `&str`.
    String::from_utf8(bytes).map_err(|_| HookError)
}

/// Encode one POSIX shell word with no expansion or command substitution.
/// An apostrophe becomes `'\''`.
pub fn shell_quote_word(value: &str, out_size: usize) -> HookResult<String> {
    if out_size < 2 {
        return Err(HookError);
    }
    let mut out = vec![b'\''];
    for &byte in value.as_bytes() {
        let piece: &[u8] = if printable(byte)? == b'\'' {
            b"'\\''"
        } else {
            std::slice::from_ref(&byte)
        };
        if out.len() + piece.len() > out_size - 2 {
            return Err(HookError);
        }
        out.extend_from_slice(piece);
    }
    if out.len() >= out_size - 1 {
        return Err(HookError);
    }
    out.push(b'\'');
    text(out)
}

/// Encode one PowerShell single-quoted word. An apostrophe is doubled, so
/// `$env` expansion and command substitution cannot happen.
pub fn powershell_quote_word(
    value: &str,
    out_size: usize,
) -> HookResult<String> {
    if out_size < 2 {
        return Err(HookError);
    }
    let mut out = vec![b'\''];
    for &byte in value.as_bytes() {
        let needed = if printable(byte)? == b'\'' { 2 } else { 1 };
        if out.len() + needed > out_size - 2 {
            return Err(HookError);
        }
        out.extend(std::iter::repeat_n(byte, needed));
    }
    if out.len() >= out_size - 1 {
        return Err(HookError);
    }
    out.push(b'\'');
    text(out)
}

/// Escape a value for `set "NAME=value"` in a batch file. `%` and `^` are
/// doubled and a double quote is refused.
pub(crate) fn escape_batch_value(
    value: &str,
    out_size: usize,
) -> HookResult<String> {
    if out_size == 0 {
        return Err(HookError);
    }
    let mut out = Vec::new();
    for &byte in value.as_bytes() {
        if printable(byte)? == b'"' {
            return Err(HookError);
        }
        let needed = if byte == b'%' || byte == b'^' { 2 } else { 1 };
        if out.len() + needed >= out_size {
            return Err(HookError);
        }
        out.extend(std::iter::repeat_n(byte, needed));
    }
    text(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_escapes_apostrophes_and_rejects_controls() {
        assert_eq!(
            shell_quote_word("/opt/mori", 64).as_deref(),
            Ok("'/opt/mori'")
        );
        assert_eq!(
            shell_quote_word("/opt/it's $HOME `x`", 64).as_deref(),
            Ok("'/opt/it'\\''s $HOME `x`'")
        );
        assert_eq!(shell_quote_word("", 2), Err(HookError));
        assert_eq!(shell_quote_word("", 3).as_deref(), Ok("''"));
        assert_eq!(shell_quote_word("a\nb", 64), Err(HookError));
        assert_eq!(shell_quote_word("a\x7fb", 64), Err(HookError));
        assert_eq!(shell_quote_word("x", 1), Err(HookError));
    }

    #[test]
    fn shell_quote_fits_the_buffer_exactly_or_fails() {
        // Two quotes, the bytes and the terminator.
        assert_eq!(shell_quote_word("abc", 6).as_deref(), Ok("'abc'"));
        assert_eq!(shell_quote_word("abc", 5), Err(HookError));
        assert_eq!(shell_quote_word("'", 7).as_deref(), Ok("''\\'''"));
        assert_eq!(shell_quote_word("'", 6), Err(HookError));
    }

    #[test]
    fn powershell_quote_doubles_apostrophes() {
        assert_eq!(
            powershell_quote_word("C:\\it's $env:X", 64).as_deref(),
            Ok("'C:\\it''s $env:X'")
        );
        assert_eq!(powershell_quote_word("abc", 6).as_deref(), Ok("'abc'"));
        assert_eq!(powershell_quote_word("abc", 5), Err(HookError));
        assert_eq!(powershell_quote_word("'", 5).as_deref(), Ok("''''"));
        assert_eq!(powershell_quote_word("'", 4), Err(HookError));
        assert_eq!(powershell_quote_word("a\tb", 64), Err(HookError));
    }

    #[test]
    fn batch_escape_doubles_percent_and_caret() {
        assert_eq!(
            escape_batch_value("C:\\50%^x", 64).as_deref(),
            Ok("C:\\50%%^^x")
        );
        assert_eq!(escape_batch_value("a\"b", 64), Err(HookError));
        assert_eq!(escape_batch_value("abc", 4).as_deref(), Ok("abc"));
        assert_eq!(escape_batch_value("abc", 3), Err(HookError));
        assert_eq!(escape_batch_value("", 1).as_deref(), Ok(""));
        assert_eq!(escape_batch_value("", 0), Err(HookError));
    }
}
