//! Ownership checks use the same snapshot passed to the conditional editors.
use std::ffi::{CString, OsStr};

use crate::config_json_like;
use crate::config_text_edit as text;

use super::registry::{AgentClientId, AgentEdit, trim_scalar};
use super::registry_json;

fn read(path: &CString) -> Result<Option<Vec<u8>>, AgentEdit> {
    config_json_like::read_document(path).map_err(|_| AgentEdit::Error)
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
    let sections = section.as_slice();
    let key = "codebase-memory-mcp";
    let result = if remove {
        config_json_like::remove_entry_if_unchanged(
            path,
            sections,
            key,
            old.as_deref(),
        )
    } else {
        config_json_like::upsert_entry_if_unchanged(
            path,
            sections,
            key,
            canonical.as_bytes(),
            old.as_deref(),
        )
    };
    Ok(if result.is_ok() {
        AgentEdit::Ok
    } else {
        AgentEdit::Error
    })
}

fn indent(line: &[u8]) -> usize {
    line.iter().take_while(|&&byte| byte == b' ').count()
}

fn line_text(mut line: &[u8]) -> &[u8] {
    while matches!(line.last(), Some(b'\r' | b'\n')) {
        line = &line[..line.len() - 1];
    }
    line
}

fn named_item(line: &[u8]) -> bool {
    let Some(value) = line.strip_prefix(b"  - name:") else {
        return false;
    };
    let value = trim_scalar(line_text(value));
    let value = value
        .iter()
        .position(|&byte| byte == b'#')
        .map_or(value, |end| value[..end].trim_ascii_end());
    value == b"codebase-memory-mcp"
}

fn continue_update(
    document: &[u8],
    binary: &str,
    remove: bool,
) -> Result<Option<Vec<u8>>, AgentEdit> {
    let quoted =
        crate::config_yaml_edit::encode_double_quoted_scalar(binary.as_bytes())
            .map_err(|_| AgentEdit::Error)?;
    let quoted = std::str::from_utf8(&quoted).map_err(|_| AgentEdit::Error)?;
    let eol = if document.windows(2).any(|pair| pair == b"\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let canonical = format!(
        "  - name: codebase-memory-mcp{eol}    command: {quoted}{eol}    args: []{eol}"
    );
    let mut lines = Vec::new();
    let mut offset = 0;
    for line in document.split_inclusive(|&byte| byte == b'\n') {
        lines.push((offset, line));
        offset += line.len();
    }
    let mut section = None;
    let mut section_end = lines.len();
    for (index, (_, line)) in lines.iter().enumerate() {
        let bare = line_text(line);
        if let Some(value) = bare.strip_prefix(b"mcpServers:") {
            let value = &value[indent(value)..];
            if section.is_some()
                || !(value.is_empty() || value.starts_with(b"#"))
            {
                return Err(AgentEdit::Error);
            }
            section = Some(index);
        } else if section.is_some()
            && section_end == lines.len()
            && indent(bare) == 0
            && !bare.is_empty()
            && !bare.starts_with(b"#")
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
                            && line[indent(line)..].starts_with(b"-")
                    })
                    .unwrap_or(section_end);
                let end =
                    lines.get(end).map_or(document.len(), |(offset, _)| *offset);
                item = Some((lines[index].0, end));
            }
        }
    }
    if let Some((start, end)) = item {
        if document.get(start..end) != Some(canonical.as_bytes()) {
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
    let prefix = if end > 0 && document[end - 1] != b'\n' {
        eol
    } else {
        ""
    };
    let heading = if section.is_some() {
        String::new()
    } else {
        format!("mcpServers:{eol}")
    };
    Ok(Some(
        [
            &document[..end],
            prefix.as_bytes(),
            heading.as_bytes(),
            canonical.as_bytes(),
            &document[end..],
        ]
        .concat(),
    ))
}

fn continue_edit(
    path: &CString,
    binary: &str,
    remove: bool,
) -> Result<AgentEdit, AgentEdit> {
    let old = read(path).ok().flatten().ok_or(AgentEdit::NotApplicable)?;
    let Some(updated) = continue_update(&old, binary, remove)? else {
        return Ok(AgentEdit::Ok);
    };
    let result = text::config_path(path.as_bytes()).and_then(|path| {
        text::write_document_bytes_if_unchanged(path, &updated, &old)
    });
    Ok(if result.is_ok() {
        AgentEdit::Ok
    } else {
        AgentEdit::Error
    })
}

pub(super) fn edit(
    id: AgentClientId,
    path: &OsStr,
    binary: &str,
    remove: bool,
) -> AgentEdit {
    if path.is_empty() || binary.is_empty() || binary.contains('\0') {
        return AgentEdit::Error;
    }
    let Ok(path) = CString::new(path.as_encoded_bytes()) else {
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
            b"name: local\n# comment \xff\nmcpServers:\n  - name: other\n    command: other\n";
        let updated = continue_update(doc, "/bin/mori", false).unwrap().unwrap();
        assert!(updated.ends_with(b"  - name: codebase-memory-mcp\n    command: \"/bin/mori\"\n    args: []\n"));
        assert_eq!(continue_update(&updated, "/bin/mori", false), Ok(None));
        assert_eq!(
            continue_update(&updated, "/bin/mori", true),
            Ok(Some(doc.to_vec()))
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
