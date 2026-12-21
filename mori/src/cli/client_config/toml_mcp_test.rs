use super::super::test_support::{Scratch, read};
use super::*;

const BINARY: &str = "/usr/local/bin/codebase-memory-mcp";
const OTHER_SERVER: &str = "[mcp_servers.other]\ncommand = \"x\"\n";

// The block installs up to v0.12 wrote: the lifecycle pair only, inside the
// markers. Upgrades and uninstalls must still recognize it as ours.
const PREVIOUS_HOOK_BLOCK: &str = "# >>> codebase-memory-mcp SessionStart >>>\n\
     [[hooks.SessionStart]]\n\
     matcher = \"startup|resume|clear|compact\"\n\n\
     [[hooks.SessionStart.hooks]]\n\
     type = \"command\"\ncommand = \"codebase-memory-mcp hook-augment\"\n\
     command_windows = \"codebase-memory-mcp hook-augment\"\ntimeout = 5\n\n\
     [[hooks.SubagentStart]]\nmatcher = \"*\"\n\n\
     [[hooks.SubagentStart.hooks]]\n\
     type = \"command\"\ncommand = \"codebase-memory-mcp hook-augment\"\n\
     command_windows = \"codebase-memory-mcp hook-augment\"\ntimeout = 5\n\
     # <<< codebase-memory-mcp SessionStart <<<\n";

fn count(text: &str, needle: &str) -> usize {
    text.matches(needle).count()
}

// cli_codex_session_hook_issue330
#[test]
fn codex_session_hook_issue330() {
    let scratch = Scratch::new();
    let cfg = scratch.write("config.toml", OTHER_SERVER);

    assert_eq!(upsert_codex_hooks(&cfg), AgentEdit::Ok);
    let d = read(&cfg);
    assert!(d.contains("[[hooks.SessionStart]]"));
    assert!(d.contains("[[hooks.SessionStart.hooks]]"));
    assert!(d.contains("[[hooks.SubagentStart]]"));
    assert!(d.contains("[[hooks.SubagentStart.hooks]]"));
    assert!(d.contains("hook-augment"));
    assert!(d.contains("timeout = 5"));
    assert!(d.contains("command_windows"));
    assert!(d.contains("[mcp_servers.other]"));
    assert_eq!(upsert_codex_hooks(&cfg), AgentEdit::Ok);
    assert_eq!(count(&read(&cfg), "[[hooks.SessionStart]]"), 1);

    assert_eq!(remove_codex_hooks(&cfg), AgentEdit::Ok);
    let d = read(&cfg);
    assert!(!d.contains("hooks.SessionStart"));
    assert!(!d.contains("hooks.SubagentStart"));
    assert!(d.contains("[mcp_servers.other]"));

    // #1432: Codex may rewrite the owned reminder as an inline assignment
    // and drop the markers.
    scratch.write(
        "config.toml",
        "[hooks]\n\
         SessionStart = [{ matcher = \"startup|resume|clear|compact\", \
         hooks = [{ type = \"command\", command = \"echo \\\"Code discovery: \
         prefer codebase-memory-mcp\\\"\" }] }]\n\n\
         [mcp_servers.codebase-memory-mcp]\n\
         command = \"/Users/me/.local/bin/codebase-memory-mcp\"\n",
    );
    assert_eq!(upsert_codex_hooks(&cfg), AgentEdit::Ok);
    let d = read(&cfg);
    assert!(!d.contains("SessionStart = ["));
    assert_eq!(count(&d, "[[hooks.SessionStart]]"), 1);
}

// cli_codex_pretooluse_hook_lifecycle
#[test]
fn codex_pretooluse_hook_lifecycle() {
    let scratch = Scratch::new();
    let cfg = scratch.write("config.toml", OTHER_SERVER);

    assert_eq!(upsert_codex_hooks(&cfg), AgentEdit::Ok);
    assert_eq!(upsert_codex_hooks(&cfg), AgentEdit::Ok);
    let d = read(&cfg);
    assert_eq!(count(&d, "[[hooks.PreToolUse]]\nmatcher = \"Bash\""), 1);
    assert_eq!(count(&d, "[[hooks.PreToolUse.hooks]]"), 1);
    assert_eq!(count(&d, "[[hooks.SessionStart]]"), 1);
    assert_eq!(remove_codex_hooks(&cfg), AgentEdit::Ok);
    let d = read(&cfg);
    assert!(!d.contains("hooks.PreToolUse"));
    assert!(d.contains("[mcp_servers.other]"));

    let previous = format!("{OTHER_SERVER}\n{PREVIOUS_HOOK_BLOCK}");
    scratch.write("config.toml", &previous);
    assert_eq!(upsert_codex_hooks(&cfg), AgentEdit::Ok);
    let d = read(&cfg);
    assert_eq!(count(&d, "[[hooks.SessionStart]]"), 1);
    assert_eq!(count(&d, "[[hooks.PreToolUse]]"), 1);

    scratch.write("config.toml", &previous);
    assert_eq!(remove_codex_hooks(&cfg), AgentEdit::Ok);
    let d = read(&cfg);
    assert!(!d.contains("hooks.SessionStart"));
    assert!(!d.contains("hook-augment"));

    // TOML cannot mix an inline array with array-of-tables entries for one
    // key, so the user's inline PreToolUse stays and ours is left out.
    scratch.write(
        "config.toml",
        "[hooks]\nPreToolUse = [{ matcher = \"Bash\", hooks = [{ type = \
         \"command\", command = \"/usr/local/bin/audit-shell\" }] }]\n",
    );
    assert_eq!(upsert_codex_hooks(&cfg), AgentEdit::Ok);
    let d = read(&cfg);
    assert!(d.contains("audit-shell"));
    assert!(!d.contains("[[hooks.PreToolUse]]"));
    assert_eq!(count(&d, "[[hooks.SessionStart]]"), 1);

    scratch.write(
        "config.toml",
        "[hooks]\nPreToolUse = [{ matcher = \"Bash\", hooks = [{ type = \
         \"command\", command = \"codebase-memory-mcp hook-augment\", \
         command_windows = \"codebase-memory-mcp hook-augment\", \
         timeout = 5 }] }]\n",
    );
    assert_eq!(upsert_codex_hooks(&cfg), AgentEdit::Ok);
    let d = read(&cfg);
    assert!(!d.contains("PreToolUse = ["));
    assert_eq!(count(&d, "[[hooks.PreToolUse]]"), 1);
}

// cli_codex_legacy_migration_rejects_linked_config
#[cfg(unix)]
#[test]
fn codex_legacy_migration_rejects_linked_config() {
    let scratch = Scratch::new();
    let original = "user_key = true\n\n[mcp_servers.codebase-memory-mcp]\n\
                    command = \"old\"\nargs = []\n";
    let target = scratch.write("user-config.toml", original);
    let config = scratch.path("config.toml");
    std::os::unix::fs::symlink(&target, &config).unwrap();

    assert_eq!(upsert_codex_mcp(BINARY, &config), AgentEdit::Error);
    assert_eq!(read(&target), original);
}

// cli_upsert_codex_mcp_fresh
#[test]
fn upsert_codex_mcp_fresh() {
    let scratch = Scratch::new();
    let config = scratch.path("config.toml");

    assert_eq!(upsert_codex_mcp(BINARY, &config), AgentEdit::Ok);
    let data = read(&config);
    assert!(data.contains("[mcp_servers.codebase-memory-mcp]"));
    assert!(data.contains(BINARY));
    // #1562: Codex passes only the names in env_vars to the server.
    assert!(
        data.contains("env_vars = [\"CBM_CACHE_DIR\", \"CBM_RUNTIME_DIR\"]")
    );
}

// cli_upsert_codex_mcp_escapes_windows_path
#[test]
fn upsert_codex_mcp_escapes_windows_path() {
    let scratch = Scratch::new();
    let config = scratch.path("config.toml");
    let binary = "C:\\Users\\Martin Vogel\\bin\\codebase-memory-mcp.exe";

    assert_eq!(upsert_codex_mcp(binary, &config), AgentEdit::Ok);
    let data = read(&config);
    assert!(
        data.contains("command = \"C:\\\\Users")
            || data.contains("command = 'C:\\Users")
    );
    assert!(data.contains("args = []"));
}

// cli_codex_mcp_keeps_foreign_tables_in_managed_region_issue2228
#[test]
fn codex_mcp_keeps_foreign_tables_in_managed_region_issue2228() {
    let prefix = "model = \"gpt-5\"\n\n[mcp_servers.codegraph]\n\
                  command = \"codegraph\"\nargs = [\"serve\", \"--mcp\"]\n";
    let foreign = "[mcp_servers.node_repl]\nargs = []\n\
         command = \"/Applications/ChatGPT.app/Contents/Resources/cua_node/\
         bin/node_repl\"\n\
         startup_timeout_sec = 120\n\n\
         [mcp_servers.node_repl.env]\n\
         NODE_REPL_NATIVE_PIPE_CONNECT_TIMEOUT_MS = \"5000\"\n\n\
         [desktop]\nfollowUpQueueMode = \"steer\"\n\n\
         [marketplaces.openai-codex]\nsource_type = \"git\"\n\
         source = \"https://github.com/openai/codex-plugin-cc.git\"\n";
    let before = format!(
        "{prefix}# >>> codebase-memory-mcp MCP >>>\n\
         [mcp_servers.codebase-memory-mcp]\n\
         command = \"/old/codebase-memory-mcp\"\n\
         args = []\n\
         startup_timeout_sec = 90\n\n{foreign}\
         # <<< codebase-memory-mcp MCP <<<\n"
    );
    let installed = format!(
        "{prefix}# >>> codebase-memory-mcp MCP >>>\n\
         [mcp_servers.codebase-memory-mcp]\n\
         command = \"/new/codebase-memory-mcp\"\n\
         args = []\n\
         env_vars = [\"CBM_CACHE_DIR\", \"CBM_RUNTIME_DIR\"]\n\
         startup_timeout_sec = 90\n\
         # <<< codebase-memory-mcp MCP <<<\n{foreign}"
    );
    let uninstalled = format!("{prefix}{foreign}");
    let scratch = Scratch::new();
    let config = scratch.write("config.toml", &before);
    let binary = "/new/codebase-memory-mcp";

    assert_eq!(upsert_codex_mcp(binary, &config), AgentEdit::Ok);
    assert_eq!(read(&config), installed);
    assert_eq!(upsert_codex_mcp(binary, &config), AgentEdit::Ok);
    assert_eq!(read(&config), installed);
    assert_eq!(remove_codex_mcp_owned(binary, &config), AgentEdit::Ok);
    assert_eq!(read(&config), uninstalled);
    // Uninstall straight from the reported state: the foreign tables are
    // still inside the markers there.
    scratch.write("config.toml", &before);
    assert_eq!(remove_codex_mcp_owned(binary, &config), AgentEdit::Ok);
    assert_eq!(read(&config), uninstalled);
}

// cli_upsert_codex_mcp_existing
#[test]
fn upsert_codex_mcp_existing() {
    let scratch = Scratch::new();
    let config = scratch.write(
        "config.toml",
        "model = \"gpt-4\"\n\n[other_setting]\nfoo = \"bar\"\n",
    );

    assert_eq!(upsert_codex_mcp(BINARY, &config), AgentEdit::Ok);
    let data = read(&config);
    assert!(data.contains("model = \"gpt-4\""));
    assert!(data.contains("[other_setting]"));
    assert!(data.contains("[mcp_servers.codebase-memory-mcp]"));
}

// cli_upsert_codex_mcp_replace
#[test]
fn upsert_codex_mcp_replace() {
    let scratch = Scratch::new();
    let config = scratch.write(
        "config.toml",
        "[mcp_servers.codebase-memory-mcp]\n\
         command = \"/old/path/codebase-memory-mcp\"\n\
         \n\
         [other_setting]\nfoo = \"bar\"\n",
    );

    assert_eq!(
        upsert_codex_mcp("/new/path/codebase-memory-mcp", &config),
        AgentEdit::Ok
    );
    let data = read(&config);
    assert!(!data.contains("/old/path"));
    assert!(data.contains("/new/path/codebase-memory-mcp"));
    assert!(data.contains("[other_setting]"));
}

// cli_codex_legacy_migration_ignores_header_text_in_multiline_string
#[test]
fn codex_legacy_migration_ignores_header_text_in_multiline_string() {
    let original = "[other]\n\
                    description = \"\"\"\n\
                    This is documentation, not a table:\n\
                    [mcp_servers.codebase-memory-mcp]\n\
                    keep this text intact\n\
                    \"\"\"\n\
                    enabled = true\n";
    let scratch = Scratch::new();
    let config = scratch.write("config.toml", original);

    assert_eq!(
        upsert_codex_mcp("/new/codebase-memory-mcp", &config),
        AgentEdit::Ok
    );
    let after = read(&config);
    assert!(after.contains(original));
    assert!(after.contains("command = \"/new/codebase-memory-mcp\""));
}

// cli_upsert_codex_mcp_adopts_codex_rewritten_table
#[test]
fn upsert_codex_mcp_adopts_codex_rewritten_table() {
    // #1720: what codex-cli 0.153.4 made of our managed block after `codex
    // mcp add orca -- /bin/echo hi`: no begin marker, no args, and the end
    // marker orphaned below the next table.
    let scratch = Scratch::new();
    let config = scratch.write(
        "config.toml",
        "model = \"gpt-5\"\n\
         \n\
         [projects.\"/tmp/x\"]\n\
         trust_level = \"trusted\"\n\
         \n\
         [mcp_servers.codebase-memory-mcp]\n\
         command = \"/opt/cbm/codebase-memory-mcp\"\n\
         env_vars = [\"CBM_CACHE_DIR\", \"CBM_RUNTIME_DIR\"]\n\
         \n\
         [mcp_servers.orca]\n\
         command = \"/bin/echo\"\n\
         args = [\"hi\"]\n\
         # <<< codebase-memory-mcp MCP <<<\n\
         \n\
         [tui]\n\
         theme = \"dark\"\n",
    );

    assert_eq!(
        upsert_codex_mcp("/new/cbm/codebase-memory-mcp", &config),
        AgentEdit::Ok
    );
    let data = read(&config);
    assert_eq!(count(&data, "[mcp_servers.codebase-memory-mcp]"), 1);
    assert!(!data.contains("/opt/cbm/"));
    assert!(data.contains("command = \"/new/cbm/codebase-memory-mcp\""));
    assert!(data.contains(
        "[mcp_servers.orca]\ncommand = \"/bin/echo\"\nargs = [\"hi\"]\n"
    ));
    assert!(data.contains("trust_level = \"trusted\""));
    assert!(data.contains("theme = \"dark\""));
    assert!(data.contains(
        "# >>> codebase-memory-mcp MCP >>>\n[mcp_servers.codebase-memory-mcp]"
    ));
}

const VIBE_TABLE: &str = "[[mcp_servers]]\nname = \"codebase-memory-mcp\"\n\
     transport = \"stdio\"\n\
     command = \"/usr/local/bin/codebase-memory-mcp\"\nargs = []\n";

// no C unit test
#[test]
fn vibe_mcp_fresh_file_round_trip() {
    let scratch = Scratch::new();
    let config = scratch.path("config.toml");

    assert_eq!(upsert_vibe_mcp(BINARY, &config), AgentEdit::Ok);
    assert_eq!(read(&config), VIBE_TABLE);
    assert_eq!(upsert_vibe_mcp(BINARY, &config), AgentEdit::Ok);
    assert_eq!(read(&config), VIBE_TABLE);
    assert_eq!(remove_vibe_mcp_owned(BINARY, &config), AgentEdit::Ok);
    assert_eq!(read(&config), "");
}

// no C unit test
#[test]
fn vibe_mcp_keeps_other_servers() {
    let original = "active_model = \"devstral\"\n\n[[mcp_servers]]\n\
                    name = \"other\"\ntransport = \"stdio\"\n\
                    command = \"other-mcp\"\n";
    let scratch = Scratch::new();
    let config = scratch.write("config.toml", original);

    assert_eq!(upsert_vibe_mcp(BINARY, &config), AgentEdit::Ok);
    assert_eq!(read(&config), format!("{original}\n{VIBE_TABLE}"));
    // The editor removes the table and leaves the blank line before it.
    let removed = format!("{original}\n");
    assert_eq!(remove_vibe_mcp_owned(BINARY, &config), AgentEdit::Ok);
    assert_eq!(read(&config), removed);
    assert_eq!(remove_vibe_mcp_owned(BINARY, &config), AgentEdit::Ok);
    assert_eq!(read(&config), removed);
}

// no C unit test
#[test]
fn vibe_mcp_leaves_a_same_name_table_with_another_body() {
    let foreign = "[[mcp_servers]]\nname = \"codebase-memory-mcp\"\n\
                   transport = \"stdio\"\ncommand = \"/elsewhere/mcp\"\n\
                   args = [\"--verbose\"]\n";
    let scratch = Scratch::new();
    let config = scratch.write("config.toml", foreign);

    assert_eq!(upsert_vibe_mcp(BINARY, &config), AgentEdit::Error);
    assert_eq!(read(&config), foreign);
    assert_eq!(remove_vibe_mcp_owned(BINARY, &config), AgentEdit::Foreign);
    assert_eq!(read(&config), foreign);
}

// no C unit test
#[test]
fn grok_mcp_round_trip_without_env_vars() {
    let original = "model = \"grok-code\"\n\n[ui]\ntheme = \"dark\"\n";
    let scratch = Scratch::new();
    let config = scratch.write("config.toml", original);

    assert_eq!(upsert_grok_mcp(BINARY, &config), AgentEdit::Ok);
    let data = read(&config);
    assert!(data.starts_with(original));
    assert!(data.ends_with(
        "# >>> codebase-memory-mcp MCP >>>\n\
         [mcp_servers.codebase-memory-mcp]\n\
         command = \"/usr/local/bin/codebase-memory-mcp\"\n\
         args = []\n\
         # <<< codebase-memory-mcp MCP <<<\n"
    ));
    assert!(!data.contains("env_vars"));
    assert_eq!(remove_grok_mcp_owned(BINARY, &config), AgentEdit::Ok);
    assert_eq!(read(&config), original);
}

// no C unit test
#[test]
fn codex_hooks_check_only_leaves_the_file_unchanged() {
    let scratch = Scratch::new();
    let cfg = scratch.write("config.toml", OTHER_SERVER);
    let command = "codebase-memory-mcp hook-augment";

    assert_eq!(
        reconcile_codex_hooks_command_detailed(
            &cfg,
            command,
            command,
            CodexHookAction::Upsert,
            true,
        ),
        Ok(true)
    );
    assert_eq!(read(&cfg), OTHER_SERVER);

    assert_eq!(upsert_codex_hooks(&cfg), AgentEdit::Ok);
    let installed = read(&cfg);
    assert_eq!(
        reconcile_codex_hooks_command(
            &cfg,
            command,
            command,
            CodexHookAction::Remove,
            true,
        ),
        AgentEdit::Ok
    );
    assert_eq!(read(&cfg), installed);
}
