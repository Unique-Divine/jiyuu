use super::*;
use serde_json::Value;
use std::os::fd::AsRawFd;

const TERMINAL: c_int = 0;
const FILE: c_int = 1;
const STREAM: c_int = 2;

unsafe extern "C" {
    fn cbm_mcp_tool_count() -> c_int;
    fn cbm_mcp_tool_name(index: c_int) -> *const c_char;
}

// C: cli_stdin_kind_classifies_file_and_pipe
#[cfg(unix)]
#[test]
fn stdin_kind_classifies_file_and_pipe() {
    let dir = crate::settings::test_dir::TestDir::new("stdin-kind");
    let file = std::fs::File::create(dir.path().join("args.json")).unwrap();
    assert_eq!(cbm_cli_stdin_kind(file.as_raw_fd()), FILE);

    let (reader, _writer) = std::io::pipe().unwrap();
    assert_eq!(cbm_cli_stdin_kind(reader.as_raw_fd()), STREAM);
}

// C: cli_stdin_args_gate_tracks_tool_schema_issue1359
#[test]
fn stdin_args_gate_tracks_tool_schema_issue1359() {
    let mut optional_only_tools = 0;
    // SAFETY: the count getter takes no arguments.
    for index in 0..unsafe { cbm_mcp_tool_count() } {
        // SAFETY: index is in the tool table's range.
        let name = unsafe { cbm_mcp_tool_name(index) };
        assert!(!name.is_null());
        // SAFETY: the tool table returns a NUL-terminated static name.
        let schema = unsafe { schema(name) }.expect("a schema");
        let root: Value = serde_json::from_str(schema).unwrap();
        let declares_properties = root
            .get("properties")
            .and_then(Value::as_object)
            .is_some_and(|properties| !properties.is_empty());
        let declares_required = root
            .get("required")
            .and_then(Value::as_array)
            .is_some_and(|required| !required.is_empty());
        if declares_properties && !declares_required {
            optional_only_tools += 1;
        }
        // SAFETY: name is a live C string in each call.
        let allowed =
            |kind| unsafe { cbm_cli_args_from_stdin_allowed(name, kind) };
        assert_eq!(allowed(FILE), declares_properties, "{schema}");
        assert_eq!(
            allowed(STREAM),
            declares_properties && declares_required,
            "{schema}"
        );
        assert!(!allowed(TERMINAL), "{schema}");
    }
    // list_projects is optional-only today, so the sweep covers that branch.
    assert!(optional_only_tools > 0);
}

#[test]
fn every_tool_schema_builds_a_valid_clap_command() {
    // SAFETY: the count getter takes no arguments.
    for index in 0..unsafe { cbm_mcp_tool_count() } {
        // SAFETY: index is in the tool table's range.
        let name = unsafe { cbm_mcp_tool_name(index) };
        // SAFETY: the tool table returns a NUL-terminated static name.
        let schema = unsafe { schema(name) };
        let name = unsafe { CStr::from_ptr(name) }.to_str().unwrap();
        let (command, fields) = query_cli::command(name, schema);
        assert!(fields.is_some(), "{name}");
        command.debug_assert();
    }
}
