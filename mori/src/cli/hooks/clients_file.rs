//! The two hooks that are not JSON: Kimi (TOML) and Hermes (YAML).

use std::ffi::CString;
use std::fs;
use std::path::Path;

use crate::{config_toml_edit, config_yaml_edit};

use super::super::command::build_augment_dialect_command;
use super::super::{BUF_8K, HookError, HookResult, Ownership};
use super::{
    HERMES_HOOK_ID, KIMI_HOOK_BEGIN, KIMI_HOOK_END, hermes_hook_item,
    hermes_pre_llm_sequence_is_empty, kimi_hook_block,
};

/// Kimi: a managed `[[hooks]]` table for UserPromptSubmit.
#[cfg(test)]
pub fn upsert_kimi_context_hook(
    config_path: &str,
    binary_path: &str,
) -> HookResult {
    upsert_kimi_context_hook_path(Path::new(config_path), binary_path)
}

pub fn upsert_kimi_context_hook_path(
    config_path: &Path,
    binary_path: &str,
) -> HookResult {
    let command = build_augment_dialect_command(binary_path, "kimi")?;
    let escaped = config_toml_edit::escape_basic_string(&command, BUF_8K)
        .map_err(|_| HookError)?;
    let block = kimi_hook_block(&escaped)?;
    managed_block(config_path, &block, true)
}

/// Remove the managed block. Foreign tables found between the markers stay.
#[cfg(test)]
pub fn remove_kimi_context_hook(config_path: &str) -> HookResult {
    remove_kimi_context_hook_path(Path::new(config_path))
}

pub fn remove_kimi_context_hook_path(config_path: &Path) -> HookResult {
    managed_block(config_path, "[[hooks]]\n", false)
}

fn managed_block(config_path: &Path, body: &str, install: bool) -> HookResult {
    let (begin, end) = (KIMI_HOOK_BEGIN, KIMI_HOOK_END);
    if install {
        config_toml_edit::upsert_managed_block_path(
            config_path,
            begin,
            end,
            body,
        )
    } else {
        config_toml_edit::remove_managed_block_owned_path(
            config_path,
            begin,
            end,
            body,
        )
    }
    .map_err(|_| HookError)
}

/// The C `read_file_str`: `None` for an unreadable file or one over 10 MB.
/// shortcut: the C opened in text mode, which on Windows turns CRLF into LF
/// before the comparison. This reads bytes. Revisit if a Windows build shows
/// a difference.
fn read_capped(path: &Path) -> Option<Vec<u8>> {
    let bytes = fs::read(path).ok()?;
    (bytes.len() <= 10 * 1024 * 1024).then_some(bytes)
}

const HERMES_SEQUENCE: [&[u8]; 2] = [b"hooks", b"pre_llm_call"];

fn hermes_item(binary_path: &str) -> HookResult<String> {
    let command = build_augment_dialect_command(binary_path, "hermes")?;
    let encoded =
        config_yaml_edit::encode_double_quoted_scalar(command.as_bytes())
            .map_err(|()| HookError)?;
    hermes_hook_item(std::str::from_utf8(&encoded).map_err(|_| HookError)?)
}

fn hermes_edit(
    config_path: &Path,
    binary_path: &str,
    remove: bool,
) -> HookResult<Ownership> {
    let item = hermes_item(binary_path)?;
    let path = CString::new(config_path.as_os_str().as_encoded_bytes())
        .map_err(|_| HookError)?;
    let identity = format!("\"{HERMES_HOOK_ID}\"");
    let status = config_yaml_edit::mapping_sequence_item(
        &path,
        &HERMES_SEQUENCE,
        b"id",
        identity.as_bytes(),
        item.as_bytes(),
        remove,
    );
    match status {
        Ok(0) => Ok(Ownership::Owned),
        Ok(1) => Ok(Ownership::Foreign),
        _ => Err(HookError),
    }
}

/// Write the Hermes `hooks.pre_llm_call` item. `Foreign` means an item with
/// our id exists in a shape we did not write, and it was left alone.
#[cfg(test)]
pub fn upsert_hermes_context_hook(
    config_path: &str,
    binary_path: &str,
) -> HookResult<Ownership> {
    upsert_hermes_context_hook_path(Path::new(config_path), binary_path)
}

pub fn upsert_hermes_context_hook_path(
    config_path: &Path,
    binary_path: &str,
) -> HookResult<Ownership> {
    hermes_edit(config_path, binary_path, false)
}

/// Remove the Hermes item, and the `pre_llm_call` key when the removal
/// leaves it empty.
#[cfg(test)]
pub fn remove_hermes_context_hook(
    config_path: &str,
    binary_path: &str,
) -> HookResult<Ownership> {
    remove_hermes_context_hook_path(Path::new(config_path), binary_path)
}

pub fn remove_hermes_context_hook_path(
    config_path: &Path,
    binary_path: &str,
) -> HookResult<Ownership> {
    let before = read_capped(config_path);
    let result = hermes_edit(config_path, binary_path, true)?;
    let (Ownership::Owned, Some(before)) = (result, before) else {
        return Ok(result);
    };
    let after = read_capped(config_path).ok_or(HookError)?;
    if before != after && hermes_pre_llm_sequence_is_empty(&after) {
        let path = CString::new(config_path.as_os_str().as_encoded_bytes())
            .map_err(|_| HookError)?;
        match config_yaml_edit::remove_mapping_entry(
            &path,
            b"hooks",
            b"pre_llm_call",
        ) {
            Ok(0) => {}
            _ => return Err(HookError),
        }
    }
    Ok(Ownership::Owned)
}

#[cfg(test)]
#[path = "clients_file_test.rs"]
mod tests;
