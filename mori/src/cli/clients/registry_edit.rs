//! Ownership checks use the same snapshot passed to the conditional editors.
use std::ffi::{CString, c_char, c_int};
use std::ptr;
use std::slice;

use super::registry::{AgentClientId, AgentEdit, trim_scalar};
use super::registry_json;

unsafe extern "C" {
    fn cbm_json_like_read_document(
        path: *const c_char,
        data: *mut *mut c_char,
        len: *mut usize,
    ) -> c_int;
    fn cbm_json_like_upsert_entry_if_unchanged(
        path: *const c_char,
        section: *const *const c_char,
        count: usize,
        key: *const c_char,
        raw: *const c_char,
        old: *const c_char,
        len: usize,
    ) -> c_int;
    fn cbm_json_like_remove_entry_if_unchanged(
        path: *const c_char,
        section: *const *const c_char,
        count: usize,
        key: *const c_char,
        old: *const c_char,
        len: usize,
    ) -> c_int;
    fn cbm_text_write_owned_document_if_unchanged(
        path: *const c_char,
        updated: *const c_char,
        old: *const c_char,
        len: usize,
    ) -> c_int;
}

fn status(value: c_int) -> AgentEdit {
    if value == 0 {
        AgentEdit::Ok
    } else {
        AgentEdit::Error
    }
}

fn read(path: &CString) -> Result<Option<Vec<u8>>, AgentEdit> {
    let mut data = ptr::null_mut();
    let mut len = 0;
    // SAFETY: path is terminated and both out parameters are writable.
    let rc = unsafe {
        cbm_json_like_read_document(path.as_ptr(), &mut data, &mut len)
    };
    match rc {
        1 => Ok(None),
        0 if !data.is_null() => {
            // SAFETY: successful read returned len readable malloc-owned bytes.
            let bytes =
                unsafe { slice::from_raw_parts(data.cast(), len) }.to_vec();
            // SAFETY: the read transfers allocation ownership to the caller.
            unsafe { libc::free(data.cast()) };
            Ok(Some(bytes))
        }
        _ => Err(AgentEdit::Error),
    }
}

fn json_edit(
    id: AgentClientId,
    path: &CString,
    binary: &str,
    remove: bool,
) -> Result<AgentEdit, AgentEdit> {
    let section = registry_json::section(id);
    let canonical = registry_json::canonical(id, binary);
    let old = read(path)?;
    let exists = old.as_ref().map_or(Ok(false), |old| {
        registry_json::ownership(old, section, &canonical)
    })?;
    if exists != remove {
        return Ok(AgentEdit::Ok);
    }
    let section_c =
        CString::new(section.unwrap_or("")).map_err(|_| AgentEdit::Error)?;
    let sections = [section_c.as_ptr()];
    let old_ptr = old
        .as_ref()
        .map_or(ptr::null(), |bytes| bytes.as_ptr().cast());
    let len = old.as_ref().map_or(0, Vec::len);
    let raw = CString::new(canonical).map_err(|_| AgentEdit::Error)?;
    // SAFETY: all C strings, the section pointer array, and the exact old
    // snapshot remain readable through the synchronous editor call.
    let rc = unsafe {
        if remove {
            cbm_json_like_remove_entry_if_unchanged(
                path.as_ptr(),
                sections.as_ptr(),
                usize::from(section.is_some()),
                c"codebase-memory-mcp".as_ptr(),
                old_ptr,
                len,
            )
        } else {
            cbm_json_like_upsert_entry_if_unchanged(
                path.as_ptr(),
                sections.as_ptr(),
                usize::from(section.is_some()),
                c"codebase-memory-mcp".as_ptr(),
                raw.as_ptr(),
                old_ptr,
                len,
            )
        }
    };
    Ok(status(rc))
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn named_item(line: &str) -> bool {
    let Some(value) = line.strip_prefix("  - name:") else {
        return false;
    };
    let value = trim_scalar(value.trim_end_matches(['\r', '\n']));
    let value = value.split_once('#').map_or(value, |(before, _)| {
        before.trim_end_matches(|c: char| c.is_ascii_whitespace())
    });
    value == "codebase-memory-mcp"
}

fn continue_update(
    document: &str,
    binary: &str,
    remove: bool,
) -> Result<Option<String>, AgentEdit> {
    if binary.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
        || binary.len() > 64 * 1024
    {
        return Err(AgentEdit::Error);
    }
    let eol = if document.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let quoted = binary.replace('\\', "\\\\").replace('"', "\\\"");
    let canonical = format!(
        "  - name: codebase-memory-mcp{eol}    command: \"{quoted}\"{eol}    args: []{eol}"
    );
    let mut lines = Vec::new();
    let mut offset = 0;
    for line in document.split_inclusive('\n') {
        lines.push((offset, line));
        offset += line.len();
    }
    let mut section = None;
    let mut section_end = lines.len();
    for (index, (_, line)) in lines.iter().enumerate() {
        let bare = line.trim_end_matches(['\r', '\n']);
        if let Some(value) = bare.strip_prefix("mcpServers:") {
            let value = value.trim_start_matches(' ');
            if section.is_some() || !(value.is_empty() || value.starts_with('#'))
            {
                return Err(AgentEdit::Error);
            }
            section = Some(index);
        } else if section.is_some()
            && section_end == lines.len()
            && indent(bare) == 0
            && !bare.is_empty()
            && !bare.starts_with('#')
        {
            section_end = index;
        }
    }
    let mut item = None;
    if let Some(section) = section {
        for index in section + 1..section_end {
            if named_item(lines[index].1) {
                if item.is_some() {
                    return Err(AgentEdit::Error);
                }
                let end = (index + 1..section_end)
                    .find(|&next| {
                        let line = lines[next].1;
                        indent(line) <= 2
                            && line.trim_start_matches(' ').starts_with('-')
                    })
                    .unwrap_or(section_end);
                let end =
                    lines.get(end).map_or(document.len(), |(offset, _)| *offset);
                item = Some((lines[index].0, end));
            }
        }
    }
    if let Some((start, end)) = item {
        if document.get(start..end) != Some(canonical.as_str()) {
            return Err(AgentEdit::Foreign);
        }
        return Ok(
            remove.then(|| [&document[..start], &document[end..]].concat())
        );
    }
    if remove {
        return Ok(None);
    }
    let end = lines
        .get(section_end)
        .map_or(document.len(), |(offset, _)| *offset);
    let prefix = if end > 0 && document.as_bytes()[end - 1] != b'\n' {
        eol
    } else {
        ""
    };
    let heading = if section.is_some() {
        String::new()
    } else {
        format!("mcpServers:{eol}")
    };
    Ok(Some(format!(
        "{}{prefix}{heading}{canonical}{}",
        &document[..end],
        &document[end..]
    )))
}

fn continue_edit(
    path: &CString,
    binary: &str,
    remove: bool,
) -> Result<AgentEdit, AgentEdit> {
    let old = read(path).ok().flatten().ok_or(AgentEdit::NotApplicable)?;
    let document = std::str::from_utf8(&old).map_err(|_| AgentEdit::Error)?;
    let Some(updated) = continue_update(document, binary, remove)? else {
        return Ok(AgentEdit::Ok);
    };
    let updated = CString::new(updated).map_err(|_| AgentEdit::Error)?;
    // SAFETY: the original byte snapshot and terminated strings are readable.
    let rc = unsafe {
        cbm_text_write_owned_document_if_unchanged(
            path.as_ptr(),
            updated.as_ptr(),
            old.as_ptr().cast(),
            old.len(),
        )
    };
    Ok(status(rc))
}

pub(super) fn edit(
    id: AgentClientId,
    path: &str,
    binary: &str,
    remove: bool,
) -> AgentEdit {
    if path.is_empty() || binary.is_empty() || binary.contains('\0') {
        return AgentEdit::Error;
    }
    let Ok(path) = CString::new(path) else {
        return AgentEdit::Error;
    };
    match id {
        AgentClientId::Pi => AgentEdit::NotApplicable,
        AgentClientId::Continue => {
            continue_edit(&path, binary, remove).unwrap_or_else(|error| error)
        }
        _ => json_edit(id, &path, binary, remove).unwrap_or_else(|error| error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_clients_continue_uses_owned_yaml_sequence_item() {
        let doc =
            "name: local\nmcpServers:\n  - name: other\n    command: other\n";
        let updated = continue_update(doc, "/bin/mori", false).unwrap().unwrap();
        assert!(updated.ends_with("  - name: codebase-memory-mcp\n    command: \"/bin/mori\"\n    args: []\n"));
        assert_eq!(continue_update(&updated, "/bin/mori", false), Ok(None));
        assert_eq!(
            continue_update(&updated, "/bin/mori", true),
            Ok(Some(doc.to_string()))
        );
        assert_eq!(
            continue_update(&updated, "/bin/other", true),
            Err(AgentEdit::Foreign)
        );
    }

    #[test]
    fn agent_clients_malformed_json_fails_byte_identically() {
        let canonical =
            registry_json::canonical(AgentClientId::Qoder, "/bin/mori");
        assert_eq!(
            registry_json::ownership(
                b"{\"mcpServers\":{",
                Some("mcpServers"),
                &canonical
            ),
            Err(AgentEdit::Error)
        );
    }

    #[test]
    fn agent_clients_refuse_foreign_and_preserve_modified_entries() {
        let canonical =
            registry_json::canonical(AgentClientId::Qoder, "/bin/mori");
        let doc = format!(
            "{{\"mcpServers\":{{\"codebase-memory-mcp\":{canonical}}}}}"
        );
        assert_eq!(
            registry_json::ownership(
                doc.as_bytes(),
                Some("mcpServers"),
                &canonical
            ),
            Ok(true)
        );
        assert_eq!(
            registry_json::ownership(
                doc.replace("/bin/mori", "/bin/foreign").as_bytes(),
                Some("mcpServers"),
                &canonical
            ),
            Err(AgentEdit::Foreign)
        );
    }
}
