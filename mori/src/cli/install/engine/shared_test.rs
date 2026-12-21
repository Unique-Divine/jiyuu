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

fn delete_config(_binary: &str, config: &std::path::Path) -> AgentEdit {
    std::fs::remove_file(config).unwrap();
    AgentEdit::Ok
}

fn keep_config(_binary: &str, _config: &std::path::Path) -> AgentEdit {
    AgentEdit::Ok
}

fn foreign_config(_binary: &str, _config: &std::path::Path) -> AgentEdit {
    AgentEdit::Foreign
}

fn broken_config(_binary: &str, _config: &std::path::Path) -> AgentEdit {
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
        instructions.map(std::path::Path::new),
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
        (vec![&absent, &legacy], "may remove entry"),
        (vec![&other, &absent], "no entry to remove"),
        (vec![], "no entry to remove"),
    ] {
        assert_eq!(Before::read(0, paths).line(0, true, "entry"), expected);
    }

    // A real run goes by what changed, whatever the files hold.
    let before = Before::read(2, [&legacy, &other, &absent]);
    assert_eq!(before.line(2, false, "entry"), "no entry to remove");
    std::fs::write(&other, "{}").unwrap();
    assert_eq!(before.line(2, false, "entry"), "removed entry");
    // An error the step recorded outranks a file it did change.
    assert_eq!(before.line(3, false, "entry"), "could not remove entry");
    let before = Before::read(0, [&legacy]);
    std::fs::remove_file(&legacy).unwrap();
    assert_eq!(before.line(0, false, "entry"), "removed entry");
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
        "Cursor: may remove MCP config entry\n\
         \x20 may remove instructions\n"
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
        engine.uninstall_generated_client_extension(
            "Pi",
            extension.as_ref(),
            dry_run,
        );
        engine.uninstall_agent_skill("Pi", &format!("{dir}/skills"), dry_run);
    }
    assert_eq!(engine.uninstall_errors, 0);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "  instructions: may remove managed context\n\
         \x20 extension: may remove managed block\n\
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

// A file the editors refuse to follow stays as it is, and the line must not
// read as if nothing of ours was there.
#[cfg(unix)]
#[test]
fn a_failed_removal_says_so() {
    let dir = scratch("failed");
    let target = format!("{dir}/target.md");
    let notes = format!("{dir}/AGENTS.md");
    let config = format!("{dir}/mcp.json");
    std::fs::write(&target, BLOCK).unwrap();
    std::os::unix::fs::symlink(&target, &notes).unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.uninstall_managed_agent_instructions("Pi", &notes, false);
    engine.uninstall_agent_mcp_instr(
        "Cursor",
        &config,
        Some(notes.as_ref()),
        false,
        keep_config,
    );
    assert_eq!(engine.uninstall_errors, 2);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "  instructions: could not remove managed context\n\
         Cursor: no MCP config entry to remove\n\
         \x20 could not remove instructions\n"
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), BLOCK);
    std::fs::remove_dir_all(dir).unwrap();
}

// C wrote a path with `%s`, byte for byte. A directory `cod\xffx` and one
// named with a literal U+FFFD must not print the same.
#[cfg(unix)]
#[test]
fn lines_and_error_reports_print_a_path_byte_for_byte() {
    use std::os::unix::ffi::OsStrExt;
    let odd = Path::new(std::ffi::OsStr::from_bytes(b"/absent/cod\xffx"));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.record_error(true, "Codex", "mcp_uninstall", odd);
    engine.record_error(true, "Codex", "mcp_uninstall", "/absent/cod\u{fffd}x");
    engine.failures_report(false);
    say!(engine, "  mcp: {}", crate::config_text_edit::shown(odd));
    assert_eq!(out, b"  mcp: /absent/cod\xffx\n");
    let has = |needle: &[u8]| err.windows(needle.len()).any(|at| at == needle);
    assert!(err.starts_with(
        b"error: agent_config agent=Codex op=mcp_uninstall \
          path=/absent/cod\xffx (target: does not exist"
    ));
    assert!(has(b"  Codex (mcp_uninstall): /absent/cod\xffx (target"));
    assert!(has(
        "  Codex (mcp_uninstall): /absent/cod\u{fffd}x (target".as_bytes()
    ));
}

// Neither JSON nor YAML can hold a string that is not UTF-8: an add is
// refused, and a removal has nothing to remove.
#[cfg(unix)]
#[test]
fn list_edits_refuse_a_value_that_is_not_utf8() {
    use crate::install::engine::{
        json_like_add_unique_string, json_like_remove_string, normalize_path,
        yaml_remove_string_list_item, yaml_upsert_string_list_item,
    };
    use std::os::unix::ffi::OsStrExt;
    let dir = scratch("bytes");
    let odd = Path::new(std::ffi::OsStr::from_bytes(b"/h/\xff/notes.md"));
    let json = format!("{dir}/config.json");
    let yaml = format!("{dir}/config.yml");
    std::fs::write(&json, "{}\n").unwrap();
    std::fs::write(&yaml, "read: []\n").unwrap();
    assert_eq!(json_like_add_unique_string(&json, "paths", odd), -1);
    assert_eq!(json_like_remove_string(&json, "paths", odd), 0);
    assert_eq!(yaml_upsert_string_list_item(&yaml, "read", odd), -1);
    assert_eq!(yaml_remove_string_list_item(&yaml, "read", odd), 0);
    assert_eq!(std::fs::read_to_string(&json).unwrap(), "{}\n");
    assert_eq!(std::fs::read_to_string(&yaml).unwrap(), "read: []\n");

    // Separators change and every other byte stays.
    let mixed = PathBuf::from(std::ffi::OsStr::from_bytes(b"c:\\h\\\xff"));
    assert_eq!(normalize_path(mixed).as_os_str().as_bytes(), b"C:/h/\xff");
    std::fs::remove_dir_all(dir).unwrap();
}
