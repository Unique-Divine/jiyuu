use super::*;

const BLOCK: &str = "# Notes\n\n<!-- codebase-memory-mcp:start -->\ngraph\n\
                     <!-- codebase-memory-mcp:end -->\n";

fn scratch(name: &str) -> String {
    let path = std::env::temp_dir().join(format!(
        "mori-shared-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path.to_str().unwrap().to_owned()
}

fn delete_config(_binary: &str, config: &str) -> AgentEdit {
    std::fs::remove_file(config).unwrap();
    AgentEdit::Ok
}

fn keep_config(_binary: &str, _config: &str) -> AgentEdit {
    AgentEdit::Ok
}

fn foreign_config(_binary: &str, _config: &str) -> AgentEdit {
    AgentEdit::Foreign
}

fn broken_config(_binary: &str, _config: &str) -> AgentEdit {
    AgentEdit::Error
}

/// What `uninstall_agent_mcp_instr` prints for one client.
fn mcp_lines(
    config: &str,
    instructions: Option<&str>,
    dry_run: bool,
    remove_mcp: McpEditFn,
) -> String {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.uninstall_agent_mcp_instr(
        "Cursor",
        config,
        instructions,
        dry_run,
        remove_mcp,
    );
    assert_eq!(engine.uninstall_errors, 0);
    assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
    String::from_utf8(out).unwrap()
}

#[test]
fn a_line_says_removed_only_when_a_file_changed() {
    let dir = scratch("line");
    let legacy = format!("{dir}/legacy.json");
    let other = format!("{dir}/other.json");
    let absent = format!("{dir}/absent.json");
    std::fs::write(&legacy, r#"{"codebase-memory-mcp": {}}"#).unwrap();
    std::fs::write(&other, r#"{"other": {}}"#).unwrap();

    // A dry run goes by the legacy text in the files.
    for (paths, expected) in [
        (vec![&absent, &legacy], "would remove entry"),
        (vec![&other, &absent], "no entry to remove"),
        (vec![], "no entry to remove"),
    ] {
        assert_eq!(Before::read(paths).line(true, "entry"), expected);
    }

    // A real run goes by what changed, whatever the files hold.
    let before = Before::read([&legacy, &other, &absent]);
    assert_eq!(before.line(false, "entry"), "no entry to remove");
    std::fs::write(&other, "{}").unwrap();
    assert_eq!(before.line(false, "entry"), "removed entry");
    let before = Before::read([&legacy]);
    std::fs::remove_file(&legacy).unwrap();
    assert_eq!(before.line(false, "entry"), "removed entry");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn mcp_and_instruction_lines_follow_what_the_step_did() {
    let dir = scratch("mcp");
    let config = format!("{dir}/mcp.json");
    let notes = format!("{dir}/AGENTS.md");
    let entry = r#"{"mcpServers": {"codebase-memory-mcp": {}}}"#;

    // Nothing installed: no claim, with or without a dry run.
    for dry_run in [true, false] {
        assert_eq!(
            mcp_lines(&config, Some(&notes), dry_run, keep_config),
            "Cursor: no MCP config entry to remove\n\
             \x20 no instructions to remove\n"
        );
    }

    std::fs::write(&config, entry).unwrap();
    std::fs::write(&notes, BLOCK).unwrap();
    assert_eq!(
        mcp_lines(&config, Some(&notes), true, delete_config),
        "Cursor: would remove MCP config entry\n\
         \x20 would remove instructions\n"
    );
    assert_eq!(std::fs::read_to_string(&config).unwrap(), entry);
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), BLOCK);

    // An entry the editor keeps is reported as kept, not as removed.
    assert_eq!(
        mcp_lines(&config, None, false, foreign_config),
        "Cursor: preserved modified or foreign MCP entry\n"
    );
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.uninstall_agent_mcp_instr(
        "Cursor",
        &config,
        None,
        false,
        broken_config,
    );
    assert_eq!(engine.uninstall_errors, 1);
    assert_eq!(out, b"Cursor: could not remove MCP config entry\n");
    assert_eq!(
        mcp_lines(&config, Some(&notes), false, delete_config),
        "Cursor: removed MCP config entry\n  removed instructions\n"
    );
    assert!(!std::fs::read_to_string(&notes).unwrap().contains("graph"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn managed_context_extension_and_skill_lines_do_not_claim_a_dry_run() {
    let dir = scratch("steps");
    let notes = format!("{dir}/AGENTS.md");
    let extension = format!("{dir}/cbmem.ts");
    std::fs::write(&notes, BLOCK).unwrap();
    std::fs::write(
        &extension,
        "// codebase-memory-mcp:start\nexport {}\n\
         // codebase-memory-mcp:end\n",
    )
    .unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    for dry_run in [true, false, false] {
        engine.uninstall_managed_agent_instructions("Pi", &notes, dry_run);
        engine.uninstall_generated_client_extension("Pi", &extension, dry_run);
        engine.uninstall_agent_skill("Pi", &format!("{dir}/skills"), dry_run);
    }
    assert_eq!(engine.uninstall_errors, 0);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "  instructions: would remove managed context\n\
         \x20 extension: would remove managed block\n\
         \x20 Pi skill: 0 would be removed\n\
         \x20 instructions: removed managed context\n\
         \x20 extension: removed managed block\n\
         \x20 Pi skill: 0 removed\n\
         \x20 instructions: no managed context to remove\n\
         \x20 extension: no managed block to remove\n\
         \x20 Pi skill: 0 removed\n"
    );
    assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
    std::fs::remove_dir_all(dir).unwrap();
}
