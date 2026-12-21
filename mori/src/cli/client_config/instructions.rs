//! Managed instruction blocks in agent instruction files.

use std::fs;
use std::path::Path;

use crate::config_text_edit::{self as text_edit, Markers};

use super::skills::{DIR_PERMS, mkdirp_path};
use super::{AgentEdit, CLI_BUF_1K, status};

pub const CMM_MARKER_START: &str = "<!-- codebase-memory-mcp:start -->";
pub const CMM_MARKER_END: &str = "<!-- codebase-memory-mcp:end -->";
pub const WINDSURF_GLOBAL_RULES_MAX_BYTES: usize = 6000;

const READ_MAX_BYTES: u64 = 10 * 1024 * 1024;

/// `read_file_str`: the file's bytes, or `None` when it cannot be read or is
/// larger than 10 MB.
pub fn read_file_str(path: &str) -> Option<Vec<u8>> {
    if fs::metadata(path).ok()?.len() > READ_MAX_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    // C opens the file in text mode, which on Windows drops the CR of each
    // CRLF and stops at Ctrl-Z.
    #[cfg(windows)]
    let bytes = {
        let end = bytes.iter().position(|&b| b == 0x1a).unwrap_or(bytes.len());
        let mut text = Vec::with_capacity(end);
        for (index, &byte) in bytes[..end].iter().enumerate() {
            if byte != b'\r' || bytes[..end].get(index + 1) != Some(&b'\n') {
                text.push(byte);
            }
        }
        text
    };
    Some(bytes)
}

/// `ensure_parent_dir`: create the directory that holds `path`.
pub fn ensure_parent_dir(path: &str) -> AgentEdit {
    ensure_parent_dir_path(Path::new(path))
}

fn ensure_parent_dir_path(path: &Path) -> AgentEdit {
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.is_empty() || bytes.len() >= CLI_BUF_1K {
        return AgentEdit::Error;
    }
    let Some(separator) =
        bytes.iter().rposition(|&byte| matches!(byte, b'/' | b'\\'))
    else {
        return AgentEdit::Ok;
    };
    if separator == 0 {
        return AgentEdit::Ok;
    }
    // SAFETY: an ASCII separator lies on an encoded character boundary.
    let parent = unsafe {
        std::ffi::OsStr::from_encoded_bytes_unchecked(&bytes[..separator])
    };
    if mkdirp_path(parent, DIR_PERMS) {
        AgentEdit::Ok
    } else {
        AgentEdit::Error
    }
}

fn upsert_block(path: &Path, content: &str, limit: usize) -> AgentEdit {
    if ensure_parent_dir_path(path) != AgentEdit::Ok {
        return AgentEdit::Error;
    }
    status(
        text_edit::config_path(path.as_os_str().as_encoded_bytes()).and_then(
            |path| {
                text_edit::upsert(
                    path,
                    Markers::new(
                        CMM_MARKER_START.as_bytes(),
                        CMM_MARKER_END.as_bytes(),
                    )?,
                    content.as_bytes(),
                    limit,
                )
            },
        ),
    )
}

/// `cbm_upsert_instructions`: write `content` between the marker comments,
/// replacing an earlier block and keeping the rest of the file.
pub fn upsert_instructions(path: &str, content: &str) -> AgentEdit {
    upsert_instructions_path(Path::new(path), content)
}

pub fn upsert_instructions_path(path: &Path, content: &str) -> AgentEdit {
    upsert_block(path, content, text_edit::MAX_BYTES)
}

/// `cbm_upsert_windsurf_rules`: the same block, refused when the file would
/// exceed Windsurf's 6000-byte limit for global rules.
pub fn upsert_windsurf_rules(path: &str, content: &str) -> AgentEdit {
    upsert_block(Path::new(path), content, WINDSURF_GLOBAL_RULES_MAX_BYTES)
}

/// `cbm_remove_instructions`: remove the marked block.
pub fn remove_instructions(path: &str) -> AgentEdit {
    remove_instructions_path(Path::new(path))
}

pub fn remove_instructions_path(path: &Path) -> AgentEdit {
    status(
        text_edit::config_path(path.as_os_str().as_encoded_bytes()).and_then(
            |path| {
                text_edit::remove_block(
                    path,
                    Markers::new(
                        CMM_MARKER_START.as_bytes(),
                        CMM_MARKER_END.as_bytes(),
                    )?,
                )
            },
        ),
    )
}

#[cfg(test)]
#[path = "instructions_test.rs"]
mod tests;
