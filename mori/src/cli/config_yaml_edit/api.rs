//! Entry points of the editor. Each checks its arguments and runs one edit
//! under the config's lock. A status of 0 is done and 1 is a foreign entry
//! left in place.

use std::ffi::CStr;

use std::ffi::c_int;

use super::mapping::edit_entry;
use super::{
    BLOCK_MAX, ITEM_MAX, KEY_MAX, PATH_DEPTH_MAX, Result, locked, require,
    sequence, string_list,
};

/// What an edit of an exactly-owned entry did.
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

/// Install `key` under the top-level mapping `section`, replacing an entry
/// of that name whatever it holds. Product code installs only entries it
/// owns; this form serves the fuzz harness.
#[cfg(any(test, feature = "native-engine-test-seams"))]
pub(crate) fn upsert_mapping_entry(
    path: &CStr,
    section: &str,
    key: &str,
    block: &str,
) -> Result<c_int> {
    locked(path, false, |path| {
        edit_entry(
            path,
            limited(section, KEY_MAX)?,
            limited(key, KEY_MAX)?,
            Some(limited(block, BLOCK_MAX)?),
            false,
            false,
        )
    })
}

fn within(bytes: &[u8], limit: usize) -> bool {
    bytes.len() <= limit && !bytes.contains(&0)
}

/// Remove `key` from the top-level mapping `section`.
pub(crate) fn remove_mapping_entry(
    path: &CStr,
    section: &[u8],
    key: &[u8],
) -> Result<c_int> {
    require(within(section, KEY_MAX) && within(key, KEY_MAX))?;
    locked(path, true, |path| {
        edit_entry(path, section, key, None, false, true)
    })
}

/// Add or remove the mapping whose `key` holds `scalar` in the sequence at
/// `sequence`. An added item is written as `canonical`.
pub(crate) fn mapping_sequence_item(
    path: &CStr,
    sequence: &[&[u8]],
    key: &[u8],
    scalar: &[u8],
    canonical: &[u8],
    remove: bool,
) -> Result<c_int> {
    require(
        (1..=PATH_DEPTH_MAX).contains(&sequence.len())
            && sequence.iter().all(|part| within(part, KEY_MAX))
            && within(key, KEY_MAX)
            && within(scalar, ITEM_MAX)
            && within(canonical, BLOCK_MAX),
    )?;
    locked(path, remove, |path| {
        sequence::edit_item(path, sequence, key, scalar, canonical, remove)
    })
}

/// Add `item` to the top-level string list `key`, or remove it.
pub(crate) fn string_list_item(
    path: &CStr,
    key: &str,
    item: &str,
    remove: bool,
) -> Result<c_int> {
    locked(path, remove, |path| {
        string_list::edit_item(
            path,
            limited(key, KEY_MAX)?,
            limited(item, ITEM_MAX)?,
            remove,
        )
    })
}
