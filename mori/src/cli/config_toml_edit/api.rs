//! Entry points of the editor. Each checks its arguments, reads the file,
//! and writes the edit back.

use std::path::Path;

use super::codex::{self, Failure};
use super::config_file::ConfigFile;
use super::managed::{self, Markers};
use super::named::{self, Operation};
use super::syntax::{bare, parse_key, text_is_safe};
use super::{Edit, Error, MAX_BYTES, Result, escape_basic_with, legacy};

const SHORT_INPUT: usize = 4096;
const MAX_PATH: usize = 32768;

/// What an edit of an exactly-owned entry did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OwnedEdit {
    Done,
    /// A same-name entry with other content was left in place.
    Foreign,
}

fn text(value: &str, max: usize, multiline: bool) -> Result<&[u8]> {
    let bytes = value.as_bytes();
    if bytes.len() <= max && text_is_safe(bytes, multiline) {
        Ok(bytes)
    } else {
        Err(Error)
    }
}

fn validate_path(path: &Path) -> Result<&Path> {
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.is_empty()
        || bytes.len() > MAX_PATH
        || bytes.iter().any(|&byte| byte < 0x20 || byte == 0x7f)
        || (cfg!(windows) && path.to_str().is_none())
    {
        return Err(Error);
    }
    Ok(path)
}

fn identifier(value: &str) -> Result<&[u8]> {
    let bytes = value.as_bytes();
    if !bytes.is_empty()
        && bytes.len() <= SHORT_INPUT
        && bytes.iter().copied().all(bare)
    {
        Ok(bytes)
    } else {
        Err(Error)
    }
}

fn markers<'a>(begin: &'a str, end: &'a str) -> Result<Markers<'a>> {
    let begin = text(begin, SHORT_INPUT, false)?;
    let end = text(end, SHORT_INPUT, false)?;
    if begin.is_empty() || end.is_empty() || begin == end {
        return Err(Error);
    }
    Ok(Markers { begin, end })
}

fn read(path: &Path) -> Result<ConfigFile<'_>> {
    let file = ConfigFile::read(path).map_err(|_| Error)?;
    if !text_is_safe(file.bytes(), true) {
        return Err(Error);
    }
    Ok(file)
}

fn apply(file: &ConfigFile<'_>, edit: Edit) -> Result<OwnedEdit> {
    match edit {
        Edit::Unchanged => Ok(OwnedEdit::Done),
        Edit::Foreign => Ok(OwnedEdit::Foreign),
        Edit::Write(out) => {
            file.write(&out).map_err(|_| Error)?;
            Ok(OwnedEdit::Done)
        }
    }
}

/// `input` as the inside of a TOML basic string. `out_size` is the size of
/// the buffer the C callers passed, terminator included.
pub(crate) fn escape_basic_string(
    input: &str,
    out_size: usize,
) -> Result<String> {
    if out_size == 0 {
        return Err(Error);
    }
    let mut out = Vec::new();
    let used =
        escape_basic_with(input.as_bytes(), out_size, |offset, bytes| {
            out.truncate(offset);
            out.extend_from_slice(bytes);
        })?;
    out.truncate(used);
    String::from_utf8(out).map_err(|_| Error)
}

fn managed_edit(
    path: &Path,
    begin: &str,
    end: &str,
    body: Option<&str>,
    install: bool,
) -> Result<()> {
    let path = validate_path(path)?;
    let markers = markers(begin, end)?;
    let body = body.map(|body| text(body, MAX_BYTES, true)).transpose()?;
    if let Some(body) = body {
        markers.validate_body(body)?;
    }
    let file = read(path)?;
    let out = if install {
        Some(managed::upsert(file.bytes(), markers, body.ok_or(Error)?)?)
    } else {
        managed::remove(file.bytes(), markers, body)?
    };
    apply(&file, out.map_or(Edit::Unchanged, Edit::Write)).map(drop)
}

/// Write `block` between the marker comments, replacing an earlier block.
#[cfg(any(test, feature = "native-engine-test-seams"))]
pub(crate) fn upsert_managed_block(
    path: &str,
    begin: &str,
    end: &str,
    block: &str,
) -> Result<()> {
    managed_edit(Path::new(path), begin, end, Some(block), true)
}

pub(crate) fn upsert_managed_block_path(
    path: &Path,
    begin: &str,
    end: &str,
    block: &str,
) -> Result<()> {
    managed_edit(path, begin, end, Some(block), true)
}

/// Remove the marked block and everything between the markers. Product code
/// removes only what it owns; this form serves the fuzz harness.
#[cfg(any(test, feature = "native-engine-test-seams"))]
pub(crate) fn remove_managed_block(
    path: &str,
    begin: &str,
    end: &str,
) -> Result<()> {
    managed_edit(Path::new(path), begin, end, None, false)
}

/// Remove the marked block. Tables other than the one that starts with
/// `owned` stay in the file.
#[cfg(any(test, feature = "native-engine-test-seams"))]
pub(crate) fn remove_managed_block_owned(
    path: &str,
    begin: &str,
    end: &str,
    owned: &str,
) -> Result<()> {
    remove_managed_block_owned_path(Path::new(path), begin, end, owned)
}

pub(crate) fn remove_managed_block_owned_path(
    path: &Path,
    begin: &str,
    end: &str,
    owned: &str,
) -> Result<()> {
    managed_edit(path, begin, end, Some(owned), false)
}

/// Remove an unmarked `[table]` that an older release wrote.
#[cfg(any(test, feature = "native-engine-test-seams"))]
pub(crate) fn remove_legacy_table(
    path_text: &str,
    table: &str,
    begin: &str,
    end: &str,
) -> Result<OwnedEdit> {
    remove_legacy_table_path(Path::new(path_text), table, begin, end)
}

pub(crate) fn remove_legacy_table_path(
    path: &Path,
    table: &str,
    begin: &str,
    end: &str,
) -> Result<OwnedEdit> {
    let path = validate_path(path)?;
    let markers = markers(begin, end)?;
    let key = parse_key(table.as_bytes())?;
    let file = read(path)?;
    match legacy::remove(file.bytes(), &key, markers)? {
        None => Ok(OwnedEdit::Done),
        // The Windows writer checks the destination before its no-op check.
        #[cfg(windows)]
        Some(Edit::Unchanged) => {
            file.write(file.bytes()).map_err(|_| Error)?;
            Ok(OwnedEdit::Done)
        }
        Some(edit) => apply(&file, edit),
    }
}

fn named_edit(
    path: &Path,
    table: &str,
    identity_key: &str,
    identity: &str,
    operation: Operation<'_>,
) -> Result<OwnedEdit> {
    let path = validate_path(path)?;
    let table = identifier(table)?;
    let identity_key = identifier(identity_key)?;
    let identity = text(identity, SHORT_INPUT, false)?;
    named::validate_body(&operation, identity_key, identity)?;
    let file = read(path)?;
    apply(
        &file,
        named::edit(file.bytes(), table, identity_key, identity, operation)?,
    )
}

/// Install `[[table]]` with `key = "value"` and exactly `body`.
#[cfg(any(test, feature = "native-engine-test-seams"))]
pub(crate) fn upsert_owned_named_array_table(
    path: &str,
    table: &str,
    key: &str,
    value: &str,
    body: &str,
) -> Result<OwnedEdit> {
    upsert_owned_named_array_table_path(Path::new(path), table, key, value, body)
}

pub(crate) fn upsert_owned_named_array_table_path(
    path: &Path,
    table: &str,
    key: &str,
    value: &str,
    body: &str,
) -> Result<OwnedEdit> {
    let body = text(body, MAX_BYTES, true)?;
    named_edit(path, table, key, value, Operation::InstallExact(body))
}

/// Remove `[[table]]` with `key = "value"` when its body is exactly `body`.
#[cfg(any(test, feature = "native-engine-test-seams"))]
pub(crate) fn remove_owned_named_array_table(
    path: &str,
    table: &str,
    key: &str,
    value: &str,
    body: &str,
) -> Result<OwnedEdit> {
    remove_owned_named_array_table_path(Path::new(path), table, key, value, body)
}

pub(crate) fn remove_owned_named_array_table_path(
    path: &Path,
    table: &str,
    key: &str,
    value: &str,
    body: &str,
) -> Result<OwnedEdit> {
    let body = text(body, MAX_BYTES, true)?;
    named_edit(path, table, key, value, Operation::RemoveExact(body))
}

/// The header name of a failure, or `none`.
pub(crate) fn codex_hook_failure_name(failure: Option<Failure>) -> &'static str {
    codex::failure_name(failure.map_or(0, |failure| failure as i32))
        .to_str()
        .unwrap_or("unknown")
}

/// Install or remove the Codex hook block. `Ok` tells whether the block
/// holds a PreToolUse hook. With `check_only` the file is not written.
#[cfg(any(test, feature = "native-engine-test-seams"))]
pub(crate) fn reconcile_codex_hooks(
    path_text: &str,
    begin: &str,
    end: &str,
    command: &str,
    windows: &str,
    upsert: bool,
    check_only: bool,
) -> std::result::Result<bool, Failure> {
    reconcile_codex_hooks_path(
        Path::new(path_text),
        begin,
        end,
        command,
        windows,
        upsert,
        check_only,
    )
}

pub(crate) fn reconcile_codex_hooks_path(
    path_text: &Path,
    begin: &str,
    end: &str,
    command: &str,
    windows: &str,
    upsert: bool,
    check_only: bool,
) -> std::result::Result<bool, Failure> {
    let argument = |_| Failure::InvalidArgument;
    let path = validate_path(path_text).map_err(argument)?;
    let markers = markers(begin, end).map_err(argument)?;
    let (command, windows) = (command.as_bytes(), windows.as_bytes());
    if command.len() > MAX_BYTES || windows.len() > MAX_BYTES {
        return Err(Failure::CommandRender);
    }
    let block = codex::build_block(command, windows, true)
        .map_err(|_| Failure::CommandRender)?;
    let file = ConfigFile::read(path).map_err(|_| Failure::ConfigRead)?;
    if !text_is_safe(file.bytes(), true) {
        return Err(Failure::UnsafeContent);
    }
    let (out, pretool) = codex::reconcile(
        file.bytes(),
        markers,
        command,
        windows,
        block,
        upsert,
    )?;
    if !check_only {
        file.write(&out).map_err(|_| Failure::ConfigWrite)?;
    }
    Ok(pretool)
}
