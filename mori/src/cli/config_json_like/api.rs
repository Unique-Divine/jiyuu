//! Entry points for Rust callers. They apply the checks of the C entry
//! points in abi.rs to borrowed Rust values.

use std::ffi::CStr;

use super::abi::{
    self, Expected, Field, Location, checked_fields, match_object, nonempty,
    valid_key, valid_string,
};
use super::edit::Edit;
use super::file::Snapshot;
use super::parser::validate_entry;
use super::{Invalid, MAX_BYTES, MAX_DEPTH, Result};

/// The shape a field's value must have (`cbm_json_like_value_shape_t`).
#[derive(Clone, Copy)]
pub(crate) enum ValueShape {
    String,
    EmptyArray,
    SingleStringArray,
    Literal,
}

/// One member of an owned object (`cbm_json_like_object_field_t`).
pub(crate) struct ObjectField<'a> {
    pub key: &'a str,
    pub shape: ValueShape,
    pub expected: Option<&'a str>,
    pub required: bool,
    pub capture: bool,
}

/// `CBM_JSON_LIKE_OBJECT_*`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ObjectMatch {
    Match,
    Missing,
    Mismatch,
    MatchWithExtras,
}

/// The file's bytes, or `None` when it does not exist.
pub(crate) fn read_document(file: &CStr) -> Result<Option<Vec<u8>>> {
    let snapshot = Snapshot::read(file).map_err(|_| Invalid)?;
    Ok(snapshot.content().map(<[u8]>::to_vec))
}

/// Compare the entry at `path` and `entry` with the owned `fields`. The
/// second value is the decoded string of the capturing field.
pub(crate) fn match_object_entry(
    document: &[u8],
    path: &[&str],
    entry: &str,
    fields: &[ObjectField<'_>],
) -> Result<(ObjectMatch, Option<Vec<u8>>)> {
    if document.len() > MAX_BYTES || fields.is_empty() {
        return Err(Invalid);
    }
    let entry = nonempty(entry.as_bytes())?;
    let path = path
        .iter()
        .map(|component| nonempty(component.as_bytes()))
        .collect::<Result<Vec<_>>>()?;
    let fields = checked_fields(
        fields
            .iter()
            .map(|field| Field {
                key: field.key.as_bytes(),
                shape: match field.shape {
                    ValueShape::String => abi::STRING,
                    ValueShape::EmptyArray => abi::EMPTY_ARRAY,
                    ValueShape::SingleStringArray => abi::SINGLE_STRING_ARRAY,
                    ValueShape::Literal => abi::LITERAL,
                },
                expected: field.expected.map(str::as_bytes),
                flags: if field.required { abi::REQUIRED } else { 0 }
                    | if field.capture { abi::CAPTURE } else { 0 },
            })
            .collect(),
    )?;
    let (result, captured) = match_object(document, &path, entry, &fields)?;
    let result = match result {
        abi::MATCH => ObjectMatch::Match,
        abi::MISSING => ObjectMatch::Missing,
        abi::MISMATCH => ObjectMatch::Mismatch,
        _ => ObjectMatch::MatchWithExtras,
    };
    Ok((result, captured))
}

fn location<'a>(
    file: &'a CStr,
    path: &[&'a str],
    key: &'a str,
) -> Result<Location<'a>> {
    if file.is_empty() || path.len() >= MAX_DEPTH {
        return Err(Invalid);
    }
    Ok(Location {
        file,
        key: valid_key(key.as_bytes())?,
        path: path
            .iter()
            .map(|component| valid_key(component.as_bytes()))
            .collect::<Result<_>>()?,
    })
}

// `None` requires the file to be absent, as a NULL snapshot does in C.
fn exact(expected: Option<&[u8]>) -> Expected {
    match expected {
        None => Expected::Exact(std::ptr::null(), 0),
        Some(bytes) => Expected::Exact(bytes.as_ptr().cast(), bytes.len()),
    }
}

/// Insert or replace `key` with the raw JSON `raw`, only while the file
/// still holds `expected`.
pub(crate) fn upsert_entry_if_unchanged(
    file: &CStr,
    path: &[&str],
    key: &str,
    raw: &[u8],
    expected: Option<&[u8]>,
) -> Result<()> {
    let location = location(file, path, key)?;
    let raw = validate_entry(raw)?;
    location.edit(Edit::Upsert(raw), exact(expected)).map(drop)
}

pub(crate) fn remove_entry_if_unchanged(
    file: &CStr,
    path: &[&str],
    key: &str,
    expected: Option<&[u8]>,
) -> Result<()> {
    location(file, path, key)?
        .edit(Edit::Remove, exact(expected))
        .map(drop)
}

/// Replace the value of member `field` inside the entry `key`.
pub(crate) fn replace_field_raw_if_unchanged(
    file: &CStr,
    path: &[&str],
    key: &str,
    field: &str,
    raw: &[u8],
    expected: Option<&[u8]>,
) -> Result<()> {
    let location = location(file, path, key)?;
    let field = nonempty(field.as_bytes())?;
    let raw = validate_entry(raw)?;
    location
        .edit(Edit::ReplaceField { key: field, raw }, exact(expected))
        .map(drop)
}

/// Add `value` to the string array `key` unless it is already there.
pub(crate) fn add_unique_string_at_path(
    file: &CStr,
    path: &[&str],
    key: &str,
    value: &str,
) -> Result<()> {
    let value = valid_string(value.as_bytes())?;
    location(file, path, key)?
        .edit(Edit::AddString(value), Expected::Any)
        .map(drop)
}

pub(crate) fn remove_string_at_path(
    file: &CStr,
    path: &[&str],
    key: &str,
    value: &str,
) -> Result<()> {
    let value = valid_string(value.as_bytes())?;
    location(file, path, key)?
        .edit(Edit::RemoveString(value), Expected::Any)
        .map(drop)
}
