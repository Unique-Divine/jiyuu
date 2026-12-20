//! Shell and PowerShell single-quoting of one word.

use super::HookResult;

/// Encode one POSIX shell word with no expansion or command substitution.
/// `out_size` is the size of the C output buffer, terminator included.
pub fn shell_quote_word(value: &str, out_size: usize) -> HookResult<String> {
    todo!()
}

/// Encode one PowerShell single-quoted word, doubling apostrophes.
pub fn powershell_quote_word(
    value: &str,
    out_size: usize,
) -> HookResult<String> {
    todo!()
}

/// Escape a value for `set "NAME=value"` in a batch file.
pub(crate) fn escape_batch_value(
    value: &str,
    out_size: usize,
) -> HookResult<String> {
    todo!()
}
