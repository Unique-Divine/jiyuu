//! Entry points for Rust callers. They apply the checks of the C entry
//! points in ffi.rs to borrowed Rust values.

use std::path::Path;

use super::codex::{self, Failure};
use super::config_file::ConfigFile;
use super::ffi::{apply, read};
use super::managed::{self, Markers};
use super::named::{self, Operation};
use super::syntax::{bare, parse_key, text_is_safe};
use super::{Edit, Error, MAX_BYTES, Result, escape_basic_with, legacy};

const SHORT_INPUT: usize = 4096;
const MAX_PATH: usize = 32768;

/// What an edit of an exactly-owned entry did (`CBM_TOML_OWNED_EDIT_*`).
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

fn path(value: &str) -> Result<&Path> {
    if text(value, MAX_PATH, false)?.is_empty() {
        return Err(Error);
    }
    Ok(Path::new(value))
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

fn owned(code: i32) -> OwnedEdit {
    if code == 0 {
        OwnedEdit::Done
    } else {
        OwnedEdit::Foreign
    }
}

/// Escape `input` for a TOML basic string. Fails when the escaped text and
/// its terminator do not fit in `capacity` bytes, as the C buffer would.
pub(crate) fn escape_basic_string(
    input: &str,
    capacity: usize,
) -> Result<String> {
    let mut out = Vec::new();
    escape_basic_with(input.as_bytes(), capacity, |offset, bytes| {
        if bytes != b"\0" {
            out.truncate(offset);
            out.extend_from_slice(bytes);
        }
    })?;
    String::from_utf8(out).map_err(|_| Error)
}

fn managed_edit(
    path_text: &str,
    begin: &str,
    end: &str,
    body: Option<&str>,
    install: bool,
) -> Result<()> {
    let path = path(path_text)?;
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
pub(crate) fn upsert_managed_block(
    path: &str,
    begin: &str,
    end: &str,
    block: &str,
) -> Result<()> {
    managed_edit(path, begin, end, Some(block), true)
}

/// Remove the marked block. Tables other than the one that starts with
/// `owned` stay in the file.
pub(crate) fn remove_managed_block_owned(
    path: &str,
    begin: &str,
    end: &str,
    owned: &str,
) -> Result<()> {
    managed_edit(path, begin, end, Some(owned), false)
}

/// Remove an unmarked `[table]` that an older release wrote.
pub(crate) fn remove_legacy_table(
    path_text: &str,
    table: &str,
    begin: &str,
    end: &str,
) -> Result<OwnedEdit> {
    let path = path(path_text)?;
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
        Some(edit) => apply(&file, edit).map(owned),
    }
}

fn named_edit(
    path_text: &str,
    table: &str,
    identity_key: &str,
    identity: &str,
    operation: Operation<'_>,
) -> Result<OwnedEdit> {
    let path = path(path_text)?;
    let table = identifier(table)?;
    let identity_key = identifier(identity_key)?;
    let identity = text(identity, SHORT_INPUT, false)?;
    let entries = named::validate_body(&operation, identity_key, identity)?;
    let file = read(path)?;
    apply(
        &file,
        named::edit(
            file.bytes(),
            table,
            identity_key,
            identity,
            operation,
            entries,
        )?,
    )
    .map(owned)
}

/// Install `[[table]]` with `key = "value"` and exactly `body`.
pub(crate) fn upsert_owned_named_array_table(
    path: &str,
    table: &str,
    key: &str,
    value: &str,
    body: &str,
) -> Result<OwnedEdit> {
    let body = text(body, MAX_BYTES, true)?;
    named_edit(path, table, key, value, Operation::InstallExact(body))
}

/// Remove `[[table]]` with `key = "value"` when its body is exactly `body`.
pub(crate) fn remove_owned_named_array_table(
    path: &str,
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
pub(crate) fn reconcile_codex_hooks(
    path_text: &str,
    begin: &str,
    end: &str,
    command: &str,
    windows: &str,
    upsert: bool,
    check_only: bool,
) -> std::result::Result<bool, Failure> {
    let argument = |_| Failure::InvalidArgument;
    let path = path(path_text).map_err(argument)?;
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
