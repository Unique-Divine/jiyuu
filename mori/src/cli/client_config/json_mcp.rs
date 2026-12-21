//! MCP server entries in JSON, JSONC and JSON5 client configs. An edit
//! replaces one entry and keeps every other byte of the file.

use std::cell::RefCell;
use std::ffi::{CStr, OsStr};

use crate::config_json_like::{
    self as json_like, ObjectField, ObjectMatch, ValueShape,
};

use super::json_text::json_string;
use super::{AgentEdit, c_path, status};

#[cfg(windows)]
#[path = "windows_probe.rs"]
mod windows_probe;

pub const DEFAULT_MCP_SERVER_NAME: &str = "codebase-memory-mcp";
pub const ANALYSIS_MCP_SERVER_NAME: &str = "codebase-memory-analysis";
pub const SCOUT_MCP_SERVER_NAME: &str = "codebase-memory-scout";
pub const ANALYSIS_PROFILE_ARGUMENT: &str = "--tool-profile=analysis";
pub const SCOUT_PROFILE_ARGUMENT: &str = "--tool-profile=scout";

/// The entry shape a client expects (`cbm_json_mcp_schema_t`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JsonMcpSchema {
    Standard,
    OpenClaw,
    VsCode,
    LocalArray,
    Cline,
    Copilot,
    Factory,
    Crush,
}

impl JsonMcpSchema {
    fn command_is_array(self) -> bool {
        self == Self::LocalArray
    }

    fn required_type(self) -> Option<&'static str> {
        match self {
            Self::VsCode | Self::Factory | Self::Crush => Some("stdio"),
            Self::LocalArray | Self::Copilot => Some("local"),
            Self::Standard | Self::OpenClaw | Self::Cline => None,
        }
    }
}

// The `command` value: a string, or a one-string array for OpenCode and Kilo.
fn command_value(binary_path: &str, schema: JsonMcpSchema) -> String {
    let command = json_string(binary_path);
    if schema.command_is_array() {
        format!("[{command}]")
    } else {
        command
    }
}

fn build_entry(
    binary_path: &str,
    schema: JsonMcpSchema,
    argument: Option<&str>,
) -> String {
    let mut entry =
        format!("{{\"command\":{}", command_value(binary_path, schema));
    if !schema.command_is_array() {
        entry.push_str(",\"args\":[");
        if let Some(argument) = argument {
            entry.push_str(&json_string(argument));
        }
        entry.push(']');
    }
    if let Some(kind) = schema.required_type() {
        entry.push_str(",\"type\":");
        entry.push_str(&json_string(kind));
    }
    entry.push('}');
    entry
}

fn ownership_fields<'a>(
    schema: JsonMcpSchema,
    argument: Option<&'a str>,
) -> Vec<ObjectField<'a>> {
    let mut fields = vec![
        ObjectField {
            key: "command",
            shape: if schema.command_is_array() {
                ValueShape::SingleStringArray
            } else {
                ValueShape::String
            },
            expected: None,
            required: true,
            capture: true,
        },
        ObjectField {
            key: "args",
            shape: if argument.is_some() {
                ValueShape::SingleStringArray
            } else {
                ValueShape::EmptyArray
            },
            expected: argument,
            required: argument.is_some(),
            capture: false,
        },
    ];
    if let Some(kind) = schema.required_type() {
        fields.push(ObjectField {
            key: "type",
            shape: ValueShape::String,
            expected: Some(kind),
            required: true,
            capture: false,
        });
    }
    fields
}

thread_local! {
    // Never filled from config content: only the running executable is
    // evidence that an entry naming another path is ours.
    static PREVIOUS_MANAGED_MCP_COMMAND: RefCell<Option<String>> =
        const { RefCell::new(None) };
}

/// The binary that started the current install or update
/// (`g_previous_managed_mcp_command`). An exact-shape entry that still names
/// it may be replaced.
pub fn previous_managed_mcp_command() -> Option<String> {
    PREVIOUS_MANAGED_MCP_COMMAND.with(|previous| previous.borrow().clone())
}

/// Run `operation` with `previous` as the previous managed binary on this
/// thread, then restore the earlier value.
#[cfg(test)]
pub fn with_previous_managed_mcp_command<T>(
    previous: Option<&str>,
    operation: impl FnOnce() -> T,
) -> T {
    let saved = PREVIOUS_MANAGED_MCP_COMMAND
        .with(|slot| slot.replace(previous.map(str::to_owned)));
    let result = operation();
    PREVIOUS_MANAGED_MCP_COMMAND.with(|slot| slot.replace(saved));
    result
}

// Equality for our own binary path (#1582): clients and installers spell one
// Windows file with either separator, and Windows ignores case. Separators
// always compare equal; case folds only on Windows.
fn paths_equal(a: &[u8], b: &[u8]) -> bool {
    let fold = |byte: u8| {
        let byte = if byte == b'\\' { b'/' } else { byte };
        if cfg!(windows) {
            byte.to_ascii_lowercase()
        } else {
            byte
        }
    };
    a.len() == b.len() && a.iter().zip(b).all(|(&a, &b)| fold(a) == fold(b))
}

fn owned_command(
    command: &[u8],
    expected_binary: Option<&str>,
    previous_managed_binary: Option<&str>,
) -> bool {
    let names = |binary: Option<&str>| {
        binary.is_some_and(|binary| {
            !binary.is_empty() && paths_equal(command, binary.as_bytes())
        })
    };
    !command.is_empty()
        && (names(expected_binary)
            || names(previous_managed_binary)
            || command == b"codebase-memory-mcp"
            || command == b"codebase-memory-mcp.exe")
}

/// `cbm_mcp_command_path_probe_safe_for_testing`: whether a command read from
/// a config may be looked up on disk. Only a drive-letter path on Windows
/// may: a UNC or device path can start SMB authentication, and a POSIX path
/// can cross autofs, NFS or FUSE before `stat` returns.
#[cfg(any(windows, test))]
pub fn mcp_command_path_probe_safe(command: &str, windows: bool) -> bool {
    let bytes = command.as_bytes();
    windows
        && bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

// Only the Windows probe builds the two stale variants.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Ownership {
    Match,
    Missing,
    Mismatch,
    MatchWithExtras,
    // Windows only: our exact shape under our name, but the command is an
    // absolute path that the fixed-drive walk reports missing. Upsert repairs
    // it and remove leaves it alone.
    Stale,
    // As `Stale`, with client-added keys. Only the command member may change.
    ExtrasStale,
    Invalid,
}

#[cfg(windows)]
fn stale(command: &[u8], extras: bool) -> Ownership {
    let missing = std::str::from_utf8(command).is_ok_and(|command| {
        windows_probe::command_availability(command)
            == windows_probe::Availability::Missing
    });
    match (missing, extras) {
        (false, _) => Ownership::Mismatch,
        (true, false) => Ownership::Stale,
        (true, true) => Ownership::ExtrasStale,
    }
}

// POSIX never looks up a path that came from a config.
#[cfg(not(windows))]
fn stale(_command: &[u8], _extras: bool) -> Ownership {
    Ownership::Mismatch
}

struct Entry<'a> {
    object_path: &'a [&'a str],
    schema: JsonMcpSchema,
    name: &'a str,
    argument: Option<&'a str>,
}

// The entry's ownership in one snapshot, and the command it names.
fn snapshot_ownership(
    document: &[u8],
    entry: &Entry<'_>,
    expected_binary: Option<&str>,
    previous_managed_binary: Option<&str>,
) -> (Ownership, Option<Vec<u8>>) {
    let fields = ownership_fields(entry.schema, entry.argument);
    let Ok((result, command)) = json_like::match_object_entry(
        document,
        entry.object_path,
        entry.name,
        &fields,
    ) else {
        return (Ownership::Invalid, None);
    };
    // C reads the captured command as a NUL-terminated string.
    let command = command.map(|mut command| {
        let end = command.iter().position(|&b| b == 0);
        command.truncate(end.unwrap_or(command.len()));
        command
    });
    let name = command.as_deref().unwrap_or_default();
    let ownership = match result {
        ObjectMatch::Match | ObjectMatch::MatchWithExtras
            if !owned_command(
                name,
                expected_binary,
                previous_managed_binary,
            ) =>
        {
            stale(name, result == ObjectMatch::MatchWithExtras)
        }
        ObjectMatch::Match => Ownership::Match,
        ObjectMatch::Missing => Ownership::Missing,
        ObjectMatch::Mismatch => Ownership::Mismatch,
        ObjectMatch::MatchWithExtras => Ownership::MatchWithExtras,
    };
    (ownership, command)
}

// Replace only the `command` member, so keys the client added survive.
fn repair_command(
    file: &CStr,
    entry: &Entry<'_>,
    binary_path: &str,
    document: &[u8],
) -> AgentEdit {
    status(json_like::replace_field_raw_if_unchanged(
        file,
        entry.object_path,
        entry.name,
        "command",
        command_value(binary_path, entry.schema).as_bytes(),
        Some(document),
    ))
}

fn upsert_entry(
    binary_path: &str,
    config_path: &OsStr,
    entry: &Entry<'_>,
) -> AgentEdit {
    let Ok(file) = std::ffi::CString::new(config_path.as_encoded_bytes()) else {
        return AgentEdit::Error;
    };
    if entry.name.is_empty() {
        return AgentEdit::Error;
    }
    let Ok(document) = json_like::read_document(&file) else {
        return AgentEdit::Error;
    };
    if let Some(document) = &document {
        let previous = previous_managed_mcp_command();
        let (ownership, command) = snapshot_ownership(
            document,
            entry,
            Some(binary_path),
            previous.as_deref(),
        );
        match ownership {
            // #1630: OpenCode writes `"enabled": true` beside our members.
            // The entry already names this binary, and a rewrite would drop
            // the client's keys, so leave it. During a relocating update the
            // entry still names the previous binary: repair that one member.
            Ownership::MatchWithExtras => {
                let via_previous = command
                    .as_deref()
                    .zip(previous.as_deref())
                    .is_some_and(|(command, previous)| {
                        command == previous.as_bytes()
                            && command != binary_path.as_bytes()
                    });
                if !via_previous {
                    return AgentEdit::Ok;
                }
                return repair_command(&file, entry, binary_path, document);
            }
            Ownership::ExtrasStale => {
                return repair_command(&file, entry, binary_path, document);
            }
            Ownership::Match | Ownership::Missing | Ownership::Stale => {}
            Ownership::Mismatch | Ownership::Invalid => {
                return AgentEdit::Error;
            }
        }
    }
    status(json_like::upsert_entry_if_unchanged(
        &file,
        entry.object_path,
        entry.name,
        build_entry(binary_path, entry.schema, entry.argument).as_bytes(),
        document.as_deref(),
    ))
}

fn remove_entry(
    config_path: &OsStr,
    entry: &Entry<'_>,
    expected_binary: Option<&str>,
) -> AgentEdit {
    let Ok(file) = std::ffi::CString::new(config_path.as_encoded_bytes()) else {
        return AgentEdit::Error;
    };
    if entry.name.is_empty() {
        return AgentEdit::Error;
    }
    let document = match json_like::read_document(&file) {
        Ok(Some(document)) => document,
        Ok(None) => return AgentEdit::Ok,
        Err(_) => return AgentEdit::Error,
    };
    match snapshot_ownership(&document, entry, expected_binary, None).0 {
        Ownership::Missing | Ownership::Mismatch | Ownership::Stale => {
            AgentEdit::Ok
        }
        Ownership::Match => status(json_like::remove_entry_if_unchanged(
            &file,
            entry.object_path,
            entry.name,
            Some(&document),
        )),
        Ownership::MatchWithExtras
        | Ownership::ExtrasStale
        | Ownership::Invalid => AgentEdit::Error,
    }
}

/// `cbm_upsert_json_named_mcp`: write the entry `entry_name` under
/// `object_path`. A same-name entry with another shape or command is left
/// alone and reported as an error.
pub fn upsert_json_named_mcp(
    binary_path: &str,
    config_path: impl AsRef<OsStr>,
    object_path: &[&str],
    schema: JsonMcpSchema,
    entry_name: &str,
    argument: Option<&str>,
) -> AgentEdit {
    upsert_entry(
        binary_path,
        config_path.as_ref(),
        &Entry {
            object_path,
            schema,
            name: entry_name,
            argument,
        },
    )
}

/// `cbm_remove_json_named_mcp`: remove the entry when it is exactly ours. A
/// missing file, a missing entry and a foreign entry are all `Ok`. An entry
/// of ours with keys the client added stays and is an error.
pub fn remove_json_named_mcp(
    config_path: impl AsRef<OsStr>,
    object_path: &[&str],
    schema: JsonMcpSchema,
    entry_name: &str,
    argument: Option<&str>,
    expected_binary: Option<&str>,
) -> AgentEdit {
    remove_entry(
        config_path.as_ref(),
        &Entry {
            object_path,
            schema,
            name: entry_name,
            argument,
        },
        expected_binary,
    )
}

fn upsert_default(
    binary_path: &str,
    config_path: impl AsRef<OsStr>,
    object_path: &[&str],
    schema: JsonMcpSchema,
) -> AgentEdit {
    upsert_json_named_mcp(
        binary_path,
        config_path,
        object_path,
        schema,
        DEFAULT_MCP_SERVER_NAME,
        None,
    )
}

fn remove_default(
    config_path: impl AsRef<OsStr>,
    object_path: &[&str],
    schema: JsonMcpSchema,
    expected_binary: Option<&str>,
) -> AgentEdit {
    remove_json_named_mcp(
        config_path,
        object_path,
        schema,
        DEFAULT_MCP_SERVER_NAME,
        None,
        expected_binary,
    )
}

// Where a client keeps its servers and the entry shape it expects.
type Client = (&'static [&'static str], JsonMcpSchema);

// A removal accepts the bare command names and an entry that names
// `binary_path`.
const EDITOR: Client = (&["mcpServers"], JsonMcpSchema::Standard);
const OPENCLAW: Client = (&["mcp", "servers"], JsonMcpSchema::OpenClaw);
const VSCODE: Client = (&["servers"], JsonMcpSchema::VsCode);
const ZED: Client = (&["context_servers"], JsonMcpSchema::Standard);
const OPENCODE: Client = (&["mcp"], JsonMcpSchema::LocalArray);
const KILO: Client = (&["mcp"], JsonMcpSchema::LocalArray);
const CLINE: Client = (&["mcpServers"], JsonMcpSchema::Cline);
const COPILOT: Client = (&["mcpServers"], JsonMcpSchema::Copilot);
const FACTORY: Client = (&["mcpServers"], JsonMcpSchema::Factory);
const CRUSH: Client = (&["mcp"], JsonMcpSchema::Crush);

/// Cursor, Gemini, OpenHands and Qwen: `mcpServers`.
#[cfg(test)]
pub fn install_editor_mcp(binary_path: &str, config_path: &str) -> AgentEdit {
    install_editor_mcp_path(binary_path, config_path)
}

pub fn install_editor_mcp_path(
    binary_path: &str,
    config_path: impl AsRef<OsStr>,
) -> AgentEdit {
    upsert_default(binary_path, config_path, EDITOR.0, EDITOR.1)
}

#[cfg(test)]
pub fn remove_editor_mcp_owned(
    binary_path: &str,
    config_path: &str,
) -> AgentEdit {
    remove_editor_mcp_owned_path(binary_path, config_path)
}

pub fn remove_editor_mcp_owned_path(
    binary_path: &str,
    config_path: impl AsRef<OsStr>,
) -> AgentEdit {
    remove_default(config_path, EDITOR.0, EDITOR.1, Some(binary_path))
}

/// OpenClaw: nested `mcp.servers`.
#[cfg(test)]
pub fn install_openclaw_mcp(binary_path: &str, config_path: &str) -> AgentEdit {
    install_openclaw_mcp_path(binary_path, config_path)
}

pub fn install_openclaw_mcp_path(
    binary_path: &str,
    config_path: impl AsRef<OsStr>,
) -> AgentEdit {
    upsert_default(binary_path, config_path, OPENCLAW.0, OPENCLAW.1)
}

#[cfg(test)]
pub fn remove_openclaw_mcp_owned(
    binary_path: &str,
    config_path: &str,
) -> AgentEdit {
    remove_openclaw_mcp_owned_path(binary_path, config_path)
}

pub fn remove_openclaw_mcp_owned_path(
    binary_path: &str,
    config_path: impl AsRef<OsStr>,
) -> AgentEdit {
    remove_default(config_path, OPENCLAW.0, OPENCLAW.1, Some(binary_path))
}

/// VS Code: `servers` with `type: stdio`.
pub fn install_vscode_mcp(
    binary_path: &str,
    config_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> AgentEdit {
    upsert_default(binary_path, config_path, VSCODE.0, VSCODE.1)
}

pub fn remove_vscode_mcp_owned(
    binary_path: &str,
    config_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> AgentEdit {
    remove_default(config_path, VSCODE.0, VSCODE.1, Some(binary_path))
}

/// Zed: `context_servers`.
#[cfg(test)]
pub fn install_zed_mcp(binary_path: &str, config_path: &str) -> AgentEdit {
    install_zed_mcp_path(binary_path, config_path)
}

pub fn install_zed_mcp_path(
    binary_path: &str,
    config_path: impl AsRef<OsStr>,
) -> AgentEdit {
    upsert_default(binary_path, config_path, ZED.0, ZED.1)
}

#[cfg(test)]
pub fn remove_zed_mcp_owned(binary_path: &str, config_path: &str) -> AgentEdit {
    remove_zed_mcp_owned_path(binary_path, config_path)
}

pub fn remove_zed_mcp_owned_path(
    binary_path: &str,
    config_path: impl AsRef<OsStr>,
) -> AgentEdit {
    remove_default(config_path, ZED.0, ZED.1, Some(binary_path))
}

/// OpenCode: `mcp` with a command array and `type: local`.
#[cfg(test)]
pub fn upsert_opencode_mcp(binary_path: &str, config_path: &str) -> AgentEdit {
    upsert_opencode_mcp_path(binary_path, config_path)
}

pub fn upsert_opencode_mcp_path(
    binary_path: &str,
    config_path: impl AsRef<OsStr>,
) -> AgentEdit {
    upsert_default(binary_path, config_path, OPENCODE.0, OPENCODE.1)
}

pub fn remove_opencode_mcp_owned_path(
    binary_path: &str,
    config_path: impl AsRef<OsStr>,
) -> AgentEdit {
    remove_default(config_path, OPENCODE.0, OPENCODE.1, Some(binary_path))
}

/// Kilo: the OpenCode shape.
pub fn upsert_kilo_mcp(
    binary_path: &str,
    config_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> AgentEdit {
    upsert_default(binary_path, config_path, KILO.0, KILO.1)
}

pub fn remove_kilo_mcp_owned(
    binary_path: &str,
    config_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> AgentEdit {
    remove_default(config_path, KILO.0, KILO.1, Some(binary_path))
}

/// Cline: `mcpServers`.
#[cfg(test)]
pub fn upsert_cline_mcp(binary_path: &str, config_path: &str) -> AgentEdit {
    upsert_cline_mcp_path(binary_path, config_path)
}

pub fn upsert_cline_mcp_path(
    binary_path: &str,
    config_path: impl AsRef<OsStr>,
) -> AgentEdit {
    upsert_default(binary_path, config_path, CLINE.0, CLINE.1)
}

#[cfg(test)]
pub fn remove_cline_mcp_owned(
    binary_path: &str,
    config_path: &str,
) -> AgentEdit {
    remove_cline_mcp_owned_path(binary_path, config_path)
}

pub fn remove_cline_mcp_owned_path(
    binary_path: &str,
    config_path: impl AsRef<OsStr>,
) -> AgentEdit {
    remove_default(config_path, CLINE.0, CLINE.1, Some(binary_path))
}

/// Copilot CLI: `mcpServers` with `type: local`.
#[cfg(test)]
pub fn upsert_copilot_mcp(binary_path: &str, config_path: &str) -> AgentEdit {
    upsert_copilot_mcp_path(binary_path, config_path)
}

pub fn upsert_copilot_mcp_path(
    binary_path: &str,
    config_path: impl AsRef<OsStr>,
) -> AgentEdit {
    upsert_default(binary_path, config_path, COPILOT.0, COPILOT.1)
}

#[cfg(test)]
pub fn remove_copilot_mcp_owned(
    binary_path: &str,
    config_path: &str,
) -> AgentEdit {
    remove_copilot_mcp_owned_path(binary_path, config_path)
}

pub fn remove_copilot_mcp_owned_path(
    binary_path: &str,
    config_path: impl AsRef<OsStr>,
) -> AgentEdit {
    remove_default(config_path, COPILOT.0, COPILOT.1, Some(binary_path))
}

/// Factory: `mcpServers` with `type: stdio`.
pub fn upsert_factory_mcp(
    binary_path: &str,
    config_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> AgentEdit {
    upsert_default(binary_path, config_path, FACTORY.0, FACTORY.1)
}

pub fn remove_factory_mcp_owned(
    binary_path: &str,
    config_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> AgentEdit {
    remove_default(config_path, FACTORY.0, FACTORY.1, Some(binary_path))
}

/// Crush: `mcp` with `type: stdio`.
#[cfg(test)]
pub fn upsert_crush_mcp(binary_path: &str, config_path: &str) -> AgentEdit {
    upsert_crush_mcp_path(binary_path, config_path)
}

pub fn upsert_crush_mcp_path(
    binary_path: &str,
    config_path: impl AsRef<OsStr>,
) -> AgentEdit {
    upsert_default(binary_path, config_path, CRUSH.0, CRUSH.1)
}

#[cfg(test)]
pub fn remove_crush_mcp_owned(
    binary_path: &str,
    config_path: &str,
) -> AgentEdit {
    remove_crush_mcp_owned_path(binary_path, config_path)
}

pub fn remove_crush_mcp_owned_path(
    binary_path: &str,
    config_path: impl AsRef<OsStr>,
) -> AgentEdit {
    remove_default(config_path, CRUSH.0, CRUSH.1, Some(binary_path))
}

/// Antigravity uses the editor `mcpServers` format.
pub fn upsert_antigravity_mcp(
    binary_path: &str,
    config_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> AgentEdit {
    install_editor_mcp_path(binary_path, config_path)
}

pub fn remove_antigravity_mcp_owned(
    binary_path: &str,
    config_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> AgentEdit {
    remove_editor_mcp_owned_path(binary_path, config_path)
}

const OPENCLAW_COMPACTION_PATH: [&str; 3] = ["agents", "defaults", "compaction"];
const OPENCLAW_COMPACTION_SECTION: &str =
    "Codebase Knowledge Graph (codebase-memory-mcp)";

fn edit_string_list(
    config_path: &OsStr,
    object_path: &[&str],
    key: &str,
    value: &str,
    add: bool,
) -> AgentEdit {
    let Ok(file) = std::ffi::CString::new(config_path.as_encoded_bytes()) else {
        return AgentEdit::Error;
    };
    status(if add {
        json_like::add_unique_string_at_path(&file, object_path, key, value)
    } else {
        json_like::remove_string_at_path(&file, object_path, key, value)
    })
}

/// `cbm_upsert_openclaw_compaction`: list our instruction section in
/// `agents.defaults.compaction.postCompactionSections`.
pub fn upsert_openclaw_compaction(config_path: impl AsRef<OsStr>) -> AgentEdit {
    edit_string_list(
        config_path.as_ref(),
        &OPENCLAW_COMPACTION_PATH,
        "postCompactionSections",
        OPENCLAW_COMPACTION_SECTION,
        true,
    )
}

/// `cbm_remove_openclaw_compaction`.
pub fn remove_openclaw_compaction(config_path: impl AsRef<OsStr>) -> AgentEdit {
    edit_string_list(
        config_path.as_ref(),
        &OPENCLAW_COMPACTION_PATH,
        "postCompactionSections",
        OPENCLAW_COMPACTION_SECTION,
        false,
    )
}

/// `cbm_upsert_crush_context_path`: add `context_path` to
/// `options.context_paths`.
pub fn upsert_crush_context_path(
    config_path: impl AsRef<OsStr>,
    context_path: &(impl AsRef<std::path::Path> + ?Sized),
) -> AgentEdit {
    // The editor refuses a string that is not UTF-8, as the C one did.
    let Some(context_path) = context_path.as_ref().to_str() else {
        return AgentEdit::Error;
    };
    edit_string_list(
        config_path.as_ref(),
        &["options"],
        "context_paths",
        context_path,
        true,
    )
}

/// `cbm_remove_crush_context_path`.
pub fn remove_crush_context_path(
    config_path: impl AsRef<OsStr>,
    context_path: &(impl AsRef<std::path::Path> + ?Sized),
) -> AgentEdit {
    // The editor refuses a string that is not UTF-8, as the C one did.
    let Some(context_path) = context_path.as_ref().to_str() else {
        return AgentEdit::Error;
    };
    edit_string_list(
        config_path.as_ref(),
        &["options"],
        "context_paths",
        context_path,
        false,
    )
}

// OpenHands loads a global server only from settings.json `mcp_config`, in
// its own shape: {transport, command, enabled} with no args array (#1826).
const OPENHANDS_FIELDS: [ObjectField<'static>; 3] = [
    ObjectField {
        key: "transport",
        shape: ValueShape::String,
        expected: Some("stdio"),
        required: true,
        capture: false,
    },
    ObjectField {
        key: "command",
        shape: ValueShape::String,
        expected: None,
        required: true,
        capture: true,
    },
    ObjectField {
        key: "enabled",
        shape: ValueShape::Literal,
        expected: Some("true"),
        required: true,
        capture: false,
    },
];

fn openhands_ownership(document: &[u8]) -> Option<ObjectMatch> {
    json_like::match_object_entry(
        document,
        &["mcp_config"],
        DEFAULT_MCP_SERVER_NAME,
        &OPENHANDS_FIELDS,
    )
    .ok()
    .map(|(ownership, _)| ownership)
}

/// `cbm_upsert_openhands_settings_mcp`: add our server to `mcp_config`. An
/// entry of ours, with or without keys the client added, is left as it is. A
/// same-name entry with another shape is an error.
pub fn upsert_openhands_settings_mcp(
    binary_path: &str,
    settings_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> AgentEdit {
    let Some(file) = c_path(settings_path) else {
        return AgentEdit::Error;
    };
    let Ok(document) = json_like::read_document(&file) else {
        return AgentEdit::Error;
    };
    if let Some(document) = &document {
        match openhands_ownership(document) {
            Some(ObjectMatch::Match | ObjectMatch::MatchWithExtras) => {
                return AgentEdit::Ok;
            }
            Some(ObjectMatch::Missing) => {}
            Some(ObjectMatch::Mismatch) | None => return AgentEdit::Error,
        }
    }
    let entry = format!(
        "{{\"transport\":\"stdio\",\"command\":{},\"enabled\":true}}",
        json_string(binary_path)
    );
    status(json_like::upsert_entry_if_unchanged(
        &file,
        &["mcp_config"],
        DEFAULT_MCP_SERVER_NAME,
        entry.as_bytes(),
        document.as_deref(),
    ))
}

/// `cbm_remove_openhands_settings_mcp`: remove the entry when it is exactly
/// ours. An entry with added keys stays and is an error.
pub fn remove_openhands_settings_mcp(
    settings_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> AgentEdit {
    let Some(file) = c_path(settings_path) else {
        return AgentEdit::Error;
    };
    let document = match json_like::read_document(&file) {
        Ok(Some(document)) => document,
        Ok(None) => return AgentEdit::Ok,
        Err(_) => return AgentEdit::Error,
    };
    match openhands_ownership(&document) {
        Some(ObjectMatch::Missing | ObjectMatch::Mismatch) => AgentEdit::Ok,
        Some(ObjectMatch::Match) => {
            status(json_like::remove_entry_if_unchanged(
                &file,
                &["mcp_config"],
                DEFAULT_MCP_SERVER_NAME,
                Some(&document),
            ))
        }
        Some(ObjectMatch::MatchWithExtras) | None => AgentEdit::Error,
    }
}

// Junie's three servers: the default one and one per tool profile.
const JUNIE_ENTRIES: [(&str, Option<&str>); 3] = [
    (DEFAULT_MCP_SERVER_NAME, None),
    (SCOUT_MCP_SERVER_NAME, Some(SCOUT_PROFILE_ARGUMENT)),
    (ANALYSIS_MCP_SERVER_NAME, Some(ANALYSIS_PROFILE_ARGUMENT)),
];

fn junie_entry(
    name: &'static str,
    argument: Option<&'static str>,
) -> Entry<'static> {
    Entry {
        object_path: &["mcpServers"],
        schema: JsonMcpSchema::Standard,
        name,
        argument,
    }
}

// Check all three entries before writing any, so a foreign one stops the
// install with the file untouched.
fn junie_preflight(binary_path: &str, config_path: &OsStr) -> AgentEdit {
    let Some(file) = c_path(config_path) else {
        return AgentEdit::Error;
    };
    let document = match json_like::read_document(&file) {
        Ok(Some(document)) => document,
        Ok(None) => return AgentEdit::Ok,
        Err(_) => return AgentEdit::Error,
    };
    let previous = previous_managed_mcp_command();
    let writable = JUNIE_ENTRIES.iter().all(|&(name, argument)| {
        matches!(
            snapshot_ownership(
                &document,
                &junie_entry(name, argument),
                Some(binary_path),
                previous.as_deref(),
            )
            .0,
            Ownership::Match | Ownership::Missing | Ownership::Stale
        )
    });
    if writable {
        AgentEdit::Ok
    } else {
        AgentEdit::Error
    }
}

/// `cbm_upsert_junie_mcp`: the default, scout and analysis servers under
/// `mcpServers`.
pub fn upsert_junie_mcp(
    binary_path: &str,
    config_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> AgentEdit {
    if junie_preflight(binary_path, config_path.as_ref()) != AgentEdit::Ok {
        return AgentEdit::Error;
    }
    let installed = JUNIE_ENTRIES.iter().all(|&(name, argument)| {
        upsert_entry(
            binary_path,
            config_path.as_ref(),
            &junie_entry(name, argument),
        ) == AgentEdit::Ok
    });
    if installed {
        AgentEdit::Ok
    } else {
        AgentEdit::Error
    }
}

// Removal tries every entry even after one fails.
fn remove_junie(
    config_path: &OsStr,
    expected_binary: Option<&str>,
) -> AgentEdit {
    let mut result = AgentEdit::Ok;
    for (name, argument) in JUNIE_ENTRIES {
        if remove_entry(
            config_path,
            &junie_entry(name, argument),
            expected_binary,
        ) != AgentEdit::Ok
        {
            result = AgentEdit::Error;
        }
    }
    result
}

/// `cbm_remove_junie_mcp_owned`.
pub fn remove_junie_mcp_owned(
    binary_path: &str,
    config_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> AgentEdit {
    remove_junie(config_path.as_ref(), Some(binary_path))
}

#[cfg(test)]
#[path = "json_mcp_test.rs"]
mod tests;
