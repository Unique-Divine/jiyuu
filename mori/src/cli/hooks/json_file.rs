//! Settings file access through the structure-preserving JSON editor.

use std::ffi::{CString, OsStr};

use crate::config_json_like;

use super::{HookError, HookResult};

fn c_path(path: &OsStr) -> HookResult<CString> {
    CString::new(path.as_encoded_bytes()).map_err(|_| HookError)
}

/// The settings document, or `None` when the file does not exist.
pub(super) fn read(path: &OsStr) -> HookResult<Option<Vec<u8>>> {
    config_json_like::read_document(&c_path(path)?).map_err(|_| HookError)
}

/// Set `hooks.<event>` to `raw`, or remove it when `raw` is `None`.
pub(super) fn edit_event(
    path: &OsStr,
    hook_event: &str,
    raw: Option<&[u8]>,
    expected: Option<&[u8]>,
) -> HookResult {
    let file = c_path(path)?;
    match raw {
        Some(raw) => config_json_like::upsert_entry_if_unchanged(
            &file,
            &["hooks"],
            hook_event,
            raw,
            expected,
        ),
        None => config_json_like::remove_entry_if_unchanged(
            &file,
            &["hooks"],
            hook_event,
            expected,
        ),
    }
    .map_err(|_| HookError)
}
