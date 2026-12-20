//! Entry points for Rust callers. They apply the checks of the C entry
//! points to borrowed Rust values.

use std::ffi::CStr;

use super::mapping::edit_entry;
use super::{
    BLOCK_MAX, ITEM_MAX, KEY_MAX, OUTPUT_MAX, Result, locked, quote, require,
    validate_item,
};

/// What an edit of an exactly-owned entry did (`CBM_YAML_IDENTITY_EDIT_*`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OwnedEdit {
    Done,
    /// A same-name entry with other content was left in place.
    Foreign,
}

fn limited(value: &str, limit: usize) -> Result<&[u8]> {
    require(value.len() <= limit)?;
    Ok(value.as_bytes())
}

fn owned_entry(
    path: &CStr,
    section: &str,
    key: &str,
    block: &str,
    remove: bool,
) -> Result<OwnedEdit> {
    require(path.to_bytes().len() <= OUTPUT_MAX)?;
    let code = locked(path, remove, |path| {
        edit_entry(
            path,
            limited(section, KEY_MAX)?,
            limited(key, KEY_MAX)?,
            Some(limited(block, BLOCK_MAX)?),
            true,
            remove,
        )
    })?;
    Ok(if code == 0 {
        OwnedEdit::Done
    } else {
        OwnedEdit::Foreign
    })
}

/// Install `key` under the top-level mapping `section` with exactly `block`
/// as its body, replacing only an entry this program wrote.
pub(crate) fn upsert_owned_mapping_entry(
    path: &CStr,
    section: &str,
    key: &str,
    block: &str,
) -> Result<OwnedEdit> {
    owned_entry(path, section, key, block, false)
}

/// Remove `key` when its body is exactly `block`.
pub(crate) fn remove_owned_mapping_entry(
    path: &CStr,
    section: &str,
    key: &str,
    block: &str,
) -> Result<OwnedEdit> {
    owned_entry(path, section, key, block, true)
}

/// `value` as a double-quoted YAML scalar.
pub(crate) fn encode_double_quoted_scalar(value: &str) -> Result<String> {
    let value = limited(value, ITEM_MAX)?;
    validate_item(value)?;
    let mut encoded = Vec::new();
    quote(&mut encoded, value)?;
    String::from_utf8(encoded).map_err(|_| ())
}
