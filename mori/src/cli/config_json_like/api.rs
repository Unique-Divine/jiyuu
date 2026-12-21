//! Entry points of the editor. Each checks its arguments, reads the file, and
//! writes the edited document back only while the file is unchanged.

use std::ffi::CStr;

pub(crate) use super::edit::ElementRemoval;
use super::edit::{Edit, lookup, update};
use super::file::{Snapshot, write};
use super::parser::{decoded_string, scan, validate_document, validate_entry};
use super::{Invalid, MAX_BYTES, MAX_DEPTH, MAX_KEY_BYTES, Result};

/// The shape a field's value must have.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValueShape {
    String,
    EmptyArray,
    SingleStringArray,
    /// A bare token such as `true`, compared with `expected` byte for byte.
    Literal,
}

/// One member of an owned object.
pub(crate) struct ObjectField<'a> {
    pub key: &'a str,
    pub shape: ValueShape,
    pub expected: Option<&'a str>,
    pub required: bool,
    pub capture: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ObjectMatch {
    Match,
    Missing,
    Mismatch,
    MatchWithExtras,
}

fn nonempty(text: &str) -> Result<&[u8]> {
    (!text.is_empty()).then_some(text.as_bytes()).ok_or(Invalid)
}

fn valid_key(key: &str) -> Result<&[u8]> {
    if key.len() > MAX_KEY_BYTES || key.chars().any(char::is_control) {
        return Err(Invalid);
    }
    Ok(key.as_bytes())
}

fn valid_string(value: &str) -> Result<&[u8]> {
    (value.len() <= MAX_BYTES)
        .then_some(value.as_bytes())
        .ok_or(Invalid)
}

/// Field keys are non-empty and distinct, a literal names its token, and
/// exactly one string-bearing field captures its value.
fn check_fields(fields: &[ObjectField<'_>]) -> Result<()> {
    let mut captures = 0;
    for (index, field) in fields.iter().enumerate() {
        nonempty(field.key)?;
        let stringless =
            matches!(field.shape, ValueShape::EmptyArray | ValueShape::Literal);
        if (field.capture && stringless)
            || (field.shape == ValueShape::Literal && field.expected.is_none())
            || fields[..index].iter().any(|prior| prior.key == field.key)
        {
            return Err(Invalid);
        }
        captures += usize::from(field.capture);
    }
    (captures == 1).then_some(()).ok_or(Invalid)
}

fn field_value(raw: &[u8], shape: ValueShape) -> Result<Option<Vec<u8>>> {
    match shape {
        ValueShape::String => decoded_string(raw).map(Some),
        ValueShape::EmptyArray => {
            if scan(raw, 0, b'[', None)?.count == 0 {
                Ok(None)
            } else {
                Err(Invalid)
            }
        }
        ValueShape::SingleStringArray => {
            let array = scan(raw, 0, b'[', None)?;
            if array.count != 1 {
                return Err(Invalid);
            }
            decoded_string(&raw[array.first.ok_or(Invalid)?..array.last_end])
                .map(Some)
        }
        // C compared the copied token through strcmp.
        ValueShape::Literal => Ok(Some(
            raw.split(|&byte| byte == 0)
                .next()
                .unwrap_or_default()
                .to_vec(),
        )),
    }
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
    let entry = nonempty(entry)?;
    let path = path
        .iter()
        .map(|component| nonempty(component))
        .collect::<Result<Vec<_>>>()?;
    check_fields(fields)?;
    if document.is_empty() {
        return Ok((ObjectMatch::Missing, None));
    }

    let mut start = validate_document(document)?;
    for key in path.iter().copied().chain([entry]) {
        let object = scan(document, start, b'{', Some(key))?;
        let Some(hit) = object.hit else {
            return Ok((ObjectMatch::Missing, None));
        };
        start = hit.value.start;
        if object.matches != 1 || document[start] != b'{' {
            return Ok((ObjectMatch::Mismatch, None));
        }
    }

    let mut capture = None;
    let mut found = 0;
    let mut members = 0;
    for field in fields {
        let object = scan(document, start, b'{', Some(field.key.as_bytes()))?;
        members = object.count;
        if object.matches > 1 || (object.matches == 0 && field.required) {
            return Ok((ObjectMatch::Mismatch, None));
        }
        let Some(hit) = object.hit else { continue };
        found += 1;
        let Ok(value) = field_value(&document[hit.value], field.shape) else {
            return Ok((ObjectMatch::Mismatch, None));
        };
        let expected = field.expected.map(str::as_bytes);
        if expected.is_some() && expected != value.as_deref() {
            return Ok((ObjectMatch::Mismatch, None));
        }
        if field.capture {
            capture = value;
        }
    }
    Ok(match capture {
        None => (ObjectMatch::Mismatch, None),
        Some(value) if members == found => (ObjectMatch::Match, Some(value)),
        Some(value) => (ObjectMatch::MatchWithExtras, Some(value)),
    })
}

/// What the file must hold for an edit to go ahead.
enum Expected<'a> {
    Any,
    /// The document the caller read, or `None` for a missing file.
    Exact(Option<&'a [u8]>),
}

struct Location<'a> {
    file: &'a CStr,
    path: Vec<&'a [u8]>,
    key: &'a [u8],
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
        key: valid_key(key)?,
        path: path
            .iter()
            .map(|component| valid_key(component))
            .collect::<Result<_>>()?,
    })
}

impl Location<'_> {
    fn edit(&self, operation: Edit<'_>, expected: Expected<'_>) -> Result<()> {
        self.edit_if(operation, expected, |_| true)
    }

    /// `edit`, writing only when `accept` approves the edited document.
    fn edit_if(
        &self,
        operation: Edit<'_>,
        expected: Expected<'_>,
        accept: impl FnOnce(&[u8]) -> bool,
    ) -> Result<()> {
        let source = Snapshot::read(self.file).map_err(|_| Invalid)?;
        let bytes = source.content();
        if let Expected::Exact(expected) = expected
            && expected != bytes
        {
            return Err(Invalid);
        }
        if let Some(updated) =
            update(bytes.unwrap_or_default(), &self.path, self.key, operation)?
        {
            if !accept(&updated) {
                return Err(Invalid);
            }
            write(self.file, &source, &updated)?;
        }
        Ok(())
    }
}

/// The document bytes, or `None` for a missing file.
pub(crate) fn read_document(file: &CStr) -> Result<Option<Vec<u8>>> {
    let snapshot = Snapshot::read(file).map_err(|_| Invalid)?;
    Ok(snapshot.content().map(<[u8]>::to_vec))
}

/// The decoded string at `key`, or `None` when the file or the key is
/// missing. Any other value, or a duplicated key on the way, is an error.
#[cfg(test)]
pub(crate) fn get_string_at_path(
    file: &CStr,
    path: &[&str],
    key: &str,
) -> Result<Option<Vec<u8>>> {
    get_string_at_path_impl(file, path, key, false)
}

pub(crate) fn get_path_string_at_path(
    file: &CStr,
    path: &[&str],
    key: &str,
) -> Result<Option<Vec<u8>>> {
    get_string_at_path_impl(file, path, key, true)
}

fn get_string_at_path_impl(
    file: &CStr,
    path: &[&str],
    key: &str,
    allow_non_utf8: bool,
) -> Result<Option<Vec<u8>>> {
    let location = location(file, path, key)?;
    let snapshot = Snapshot::read(file).map_err(|_| Invalid)?;
    let document = snapshot.content().unwrap_or_default();
    lookup(document, &location.path, location.key, allow_non_utf8)?
        .map(|range| decoded_string(&document[range]))
        .transpose()
}

/// Insert or replace `key` with the raw JSON `raw`, whatever the file holds.
/// Product code edits against a snapshot; this form serves the fuzz harness.
#[cfg(any(test, feature = "native-engine-test-seams"))]
pub(crate) fn upsert_entry(
    file: &CStr,
    path: &[&str],
    key: &str,
    raw: &[u8],
) -> Result<()> {
    let location = location(file, path, key)?;
    location.edit(Edit::Upsert(validate_entry(raw)?), Expected::Any)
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
    location.edit(Edit::Upsert(raw), Expected::Exact(expected))
}

pub(crate) fn remove_entry_if_unchanged(
    file: &CStr,
    path: &[&str],
    key: &str,
    expected: Option<&[u8]>,
) -> Result<()> {
    location(file, path, key)?.edit(Edit::Remove, Expected::Exact(expected))
}

/// Delete elements of the array `key`, each against the result of the
/// removal before it. Every other byte of the file stays as it is. The
/// file is written only when `accept` approves the edited document: the
/// caller picked the indexes with its own parser, and this is where it
/// confirms that both parsers counted the same elements.
pub(crate) fn remove_array_elements_if_unchanged(
    file: &CStr,
    path: &[&str],
    key: &str,
    removals: &[ElementRemoval<'_>],
    expected: Option<&[u8]>,
    accept: impl FnOnce(&[u8]) -> bool,
) -> Result<()> {
    location(file, path, key)?.edit_if(
        Edit::RemoveElements(removals),
        Expected::Exact(expected),
        accept,
    )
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
    let field = nonempty(field)?;
    let raw = validate_entry(raw)?;
    location.edit(
        Edit::ReplaceField { key: field, raw },
        Expected::Exact(expected),
    )
}

/// Add `value` to the string array `key` unless it is already there.
pub(crate) fn add_unique_string_at_path(
    file: &CStr,
    path: &[&str],
    key: &str,
    value: &str,
) -> Result<()> {
    let value = valid_string(value)?;
    location(file, path, key)?.edit(Edit::AddString(value), Expected::Any)
}

pub(crate) fn remove_string_at_path(
    file: &CStr,
    path: &[&str],
    key: &str,
    value: &str,
) -> Result<()> {
    let value = valid_string(value)?;
    location(file, path, key)?.edit(Edit::RemoveString(value), Expected::Any)
}

#[cfg(test)]
#[path = "api_test.rs"]
mod tests;
