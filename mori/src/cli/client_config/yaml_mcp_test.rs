use super::super::test_support::{Scratch, read};
use super::*;

const BINARY: &str = "/opt/codebase-memory-mcp";
const HERMES_ENTRY: &str =
    "  codebase-memory-mcp:\n    command: \"/opt/codebase-memory-mcp\"\n";
const GOOSE_ENTRY: &str = "  codebase-memory-mcp:\n    \
     name: codebase-memory-mcp\n    type: stdio\n    \
     cmd: \"/opt/codebase-memory-mcp\"\n    args: []\n    enabled: true\n";

// cli_goose_block_carries_required_name_issue1675
#[test]
fn goose_block_carries_required_name_issue1675() {
    let block = build_yaml_stdio_mcp_block(BINARY, true).unwrap();
    assert!(block.contains("name: codebase-memory-mcp\n"));
    assert!(block.contains("type: stdio\n"));
    assert!(block.contains("enabled: true\n"));

    let block = build_yaml_stdio_mcp_block(BINARY, false).unwrap();
    assert!(!block.contains("name:"));
}

// Install into a missing file and beside another entry, remove again, and
// leave an entry the user changed.
fn owned_round_trip(
    upsert: fn(&str, &str) -> AgentEdit,
    remove: fn(&str, &str) -> AgentEdit,
    section: &str,
    entry: &str,
) {
    let scratch = Scratch::new();
    let fresh = scratch.path("fresh.yaml");
    assert_eq!(upsert(BINARY, &fresh), AgentEdit::Ok);
    assert_eq!(read(&fresh), format!("{section}:\n{entry}"));
    assert_eq!(upsert(BINARY, &fresh), AgentEdit::Ok);
    assert_eq!(read(&fresh), format!("{section}:\n{entry}"));
    assert_eq!(remove(BINARY, &fresh), AgentEdit::Ok);
    assert_eq!(read(&fresh), format!("{section}: {{}}\n"));

    let original =
        format!("model: x\n{section}:\n  other:\n    command: other\n");
    let config = scratch.write("config.yaml", &original);
    assert_eq!(upsert(BINARY, &config), AgentEdit::Ok);
    assert_eq!(read(&config), format!("{original}{entry}"));
    assert_eq!(remove(BINARY, &config), AgentEdit::Ok);
    assert_eq!(read(&config), original);
    assert_eq!(remove(BINARY, &config), AgentEdit::Ok);
    assert_eq!(read(&config), original);

    let modified = format!("{section}:\n{entry}    timeout: 30\n");
    let config = scratch.write("modified.yaml", &modified);
    assert_eq!(remove(BINARY, &config), AgentEdit::Foreign);
    assert_eq!(read(&config), modified);
    assert_eq!(upsert(BINARY, &config), AgentEdit::Error);
    assert_eq!(read(&config), modified);
}

// no C unit test
#[test]
fn hermes_mcp_owned_round_trip() {
    owned_round_trip(
        upsert_hermes_mcp,
        remove_hermes_mcp_owned,
        "mcp_servers",
        HERMES_ENTRY,
    );
}

// no C unit test
#[test]
fn goose_mcp_owned_round_trip() {
    owned_round_trip(
        upsert_goose_mcp,
        remove_goose_mcp_owned,
        "extensions",
        GOOSE_ENTRY,
    );
}
