use super::*;
use crate::settings::test_dir::TestDir;
use std::fs;

const BINARY: &str = "/opt/mori/bin/mori";

// C: cli_install_mori_claude_mcp_keeps_other_servers
#[test]
fn claude_entry_keeps_other_keys_and_servers() {
    let dir = TestDir::new("mori-mcp-claude");
    let config = dir.path().join(".claude.json");
    fs::write(
        &config,
        "{\"theme\":\"dark\",\"mcpServers\":{\"other\":\
         {\"command\":\"/bin/other\",\"args\":[]}}}\n",
    )
    .unwrap();
    let edit = install_claude(BINARY, config.to_str().unwrap(), None);
    assert_eq!(edit, AgentEdit::Ok);
    let data = fs::read_to_string(&config).unwrap();
    for kept in [
        "\"theme\"",
        "\"/bin/other\"",
        "\"mori-graph\"",
        "\"/opt/mori/bin/mori\"",
    ] {
        assert!(data.contains(kept), "{kept}\n{data}");
    }
}

// C: cli_install_preserves_manually_registered_mori_graph
#[test]
fn a_manual_mori_graph_entry_is_refused_and_kept() {
    const CLAUDE_ENTRY: &str = "{\"mcpServers\":{\"mori-graph\":{\
        \"command\":\"/home/user/.local/share/mise/shims/codebase-memory-mcp\",\
        \"args\":[\"--ui=false\"],\"env\":{\"CBM_CACHE_DIR\":\"/graph/cache\"}}}}\n";
    const CODEX_ENTRY: &str = "[mcp_servers.mori-graph]\n\
        command = \"/home/user/.local/share/mise/shims/codebase-memory-mcp\"\n\
        args = [\"--ui=false\"]\n\
        env_vars = [\"CBM_CACHE_DIR\", \"CBM_RUNTIME_DIR\"]\n";
    let dir = TestDir::new("mori-mcp-existing");
    let claude = dir.path().join(".claude.json");
    let codex = dir.path().join("config.toml");
    fs::write(&claude, CLAUDE_ENTRY).unwrap();
    fs::write(&codex, CODEX_ENTRY).unwrap();
    assert_ne!(
        install_claude(BINARY, claude.to_str().unwrap(), None),
        AgentEdit::Ok
    );
    assert_ne!(
        install_codex(BINARY, codex.to_str().unwrap(), None),
        AgentEdit::Ok
    );
    assert_eq!(fs::read_to_string(&claude).unwrap(), CLAUDE_ENTRY);
    assert_eq!(fs::read_to_string(&codex).unwrap(), CODEX_ENTRY);
}

// APFS refuses to create a name that is not UTF-8.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn registers_in_non_utf8_client_directories() {
    use std::os::unix::ffi::OsStrExt;
    let dir = TestDir::new("mori-mcp-byte-path");
    let client = dir.path().join(std::ffi::OsStr::from_bytes(b"client-\xff"));
    fs::create_dir(&client).unwrap();
    for name in [".claude.json", "config.toml"] {
        let config = client.join(name);
        let edit = if name.ends_with(".json") {
            install_claude(BINARY, &config, None)
        } else {
            install_codex(BINARY, &config, None)
        };
        assert_eq!(edit, AgentEdit::Ok);
        assert!(fs::read_to_string(config).unwrap().contains(BINARY));
    }
}
