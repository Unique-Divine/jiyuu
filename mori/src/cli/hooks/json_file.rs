//! Settings file access through the structure-preserving JSON editor.

use std::ffi::CString;

use crate::config_json_like;

use super::{HookError, HookResult};

fn c_path(path: &str) -> HookResult<CString> {
    CString::new(path).map_err(|_| HookError)
}

/// The settings document, or `None` when the file does not exist.
pub(super) fn read(path: &str) -> HookResult<Option<Vec<u8>>> {
    config_json_like::read_document(&c_path(path)?).map_err(|_| HookError)
}

/// Set `hooks.<event>` to `raw`, or remove it when `raw` is `None`.
pub(super) fn edit_event(
    path: &str,
    hook_event: &str,
    raw: Option<&[u8]>,
    expected: Option<&[u8]>,
) -> HookResult {
    config_json_like::edit_entry_if_unchanged(
        &c_path(path)?,
        &["hooks"],
        hook_event,
        raw,
        expected,
    )
    .map_err(|_| HookError)
}
