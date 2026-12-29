//! The cases of the C suite tests/test_config_toml_edit.c, against the Rust
//! entry points. Each test names the C case it came from.

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};

use super::config_file::rust_hook::{WritePhase, hook};
use super::*;

const BEGIN: &str = "# BEGIN codebase-memory-mcp";
const END: &str = "# END codebase-memory-mcp";
const TABLE: &str = "mcp_servers";
const KEY: &str = "name";
const IDENTITY: &str = "codebase-memory-mcp";
const BODY: &str = concat!(
    "name = \"codebase-memory-mcp\"\n",
    "command = \"codebase-memory-mcp\"\n",
);
const LEGACY_TABLE: &str = "mcp_servers.codebase-memory-mcp";
const CODEX_BEGIN: &str = "# >>> codebase-memory-mcp SessionStart >>>";
const CODEX_END: &str = "# <<< codebase-memory-mcp SessionStart <<<";
const CODEX_COMMAND: &str = "codebase-memory-mcp hook-augment";
const CODEX_BLOCK: &str = concat!(
    "[[hooks.SessionStart]]\n",
    "matcher = \"startup|resume|clear|compact\"\n\n",
    "[[hooks.SessionStart.hooks]]\n",
    "type = \"command\"\ncommand = \"/opt/codebase-memory-mcp hook-augment\"\n",
    "command_windows = \"& C:\\\\bin\\\\codebase-memory-mcp.exe hook-augment\"\ntimeout = 5\n\n",
    "[[hooks.SubagentStart]]\nmatcher = \"*\"\n\n",
    "[[hooks.SubagentStart.hooks]]\n",
    "type = \"command\"\ncommand = \"/opt/codebase-memory-mcp hook-augment\"\n",
    "command_windows = \"& C:\\\\bin\\\\codebase-memory-mcp.exe hook-augment\"\ntimeout = 5\n",
);

struct Fixture {
    dir: PathBuf,
    path: String,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let dir = std::env::temp_dir().join(format!(
                "mori-toml-editor-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            match fs::create_dir(&dir) {
                Ok(()) => {
                    let path = dir.join("config.toml");
                    return Self {
                        path: path.to_str().unwrap().to_owned(),
                        dir,
                    };
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("{error}"),
            }
        }
    }

    fn sibling(&self, name: &str) -> String {
        self.dir.join(name).to_str().unwrap().to_owned()
    }

    fn write(&self, content: &str) {
        fs::write(&self.path, content).unwrap();
    }

    fn read(&self) -> String {
        read(&self.path)
    }

    // Staged files share the document's name as a prefix.
    fn temp_count(&self) -> usize {
        fs::read_dir(&self.dir)
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("config.toml.")
            })
            .count()
    }

    fn upsert(&self, block: &str) -> Result<()> {
        upsert_managed_block(&self.path, BEGIN, END, block)
    }

    fn remove(&self) -> Result<()> {
        remove_managed_block(&self.path, BEGIN, END)
    }

    fn upsert_owned(&self, body: &str) -> Result<OwnedEdit> {
        upsert_owned_named_array_table(&self.path, TABLE, KEY, IDENTITY, body)
    }

    fn remove_owned(&self, body: &str) -> Result<OwnedEdit> {
        remove_owned_named_array_table(&self.path, TABLE, KEY, IDENTITY, body)
    }

    fn remove_legacy(&self) -> Result<OwnedEdit> {
        remove_legacy_table(&self.path, LEGACY_TABLE, BEGIN, END)
    }

    fn codex_commands(
        &self,
        command: &str,
        windows: &str,
        upsert: bool,
        check_only: bool,
    ) -> std::result::Result<bool, CodexHookFailure> {
        reconcile_codex_hooks(
            &self.path,
            CODEX_BEGIN,
            CODEX_END,
            command,
            windows,
            upsert,
            check_only,
        )
    }

    fn codex(
        &self,
        upsert: bool,
        check_only: bool,
    ) -> std::result::Result<bool, CodexHookFailure> {
        self.codex_commands(CODEX_COMMAND, CODEX_COMMAND, upsert, check_only)
    }

    // A failed managed upsert leaves the document byte-identical.
    fn managed_upsert_fails_unchanged(&self, original: &str, block: &str) {
        self.write(original);
        assert!(self.upsert(block).is_err(), "{original}");
        assert_eq!(self.read(), original);
    }

    // A failed owned-table install leaves the document byte-identical.
    fn owned_upsert_fails_unchanged(&self, original: &str, body: &str) {
        self.write(original);
        assert!(self.upsert_owned(body).is_err(), "{original}\n{body}");
        assert_eq!(self.read(), original);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap()
}

fn count(text: &str, needle: &str) -> usize {
    text.matches(needle).count()
}

// Every newline of a CRLF document follows a carriage return.
fn assert_crlf_only(text: &str) {
    for (at, _) in text.match_indices('\n') {
        assert!(at > 0 && text.as_bytes()[at - 1] == b'\r');
    }
}

// A concurrent writer that runs once at `phase`. It moves the document to
// `backup` first when given one, so the new file has another identity.
fn race(
    phase: WritePhase,
    content: &'static str,
    backup: Option<String>,
) -> Rc<Cell<bool>> {
    let ran = Rc::new(Cell::new(false));
    let done = Rc::clone(&ran);
    hook(phase, move |path: &Path| {
        if let Some(backup) = backup {
            fs::rename(path, backup).unwrap();
        }
        fs::write(path, content).unwrap();
        done.set(true);
    });
    ran
}

// C: config_toml_rejects_stale_content_and_identity
#[test]
fn rejects_stale_content_and_identity() {
    let fixture = Fixture::new();
    let backup = fixture.sibling("original.toml");
    fixture.write("keep = true\n");

    let changed = race(WritePhase::Precommit, "concurrent = true\n", None);
    assert!(fixture.upsert("owned = true\n").is_err());
    assert!(changed.get());
    assert_eq!(fixture.read(), "concurrent = true\n");
    assert_eq!(fixture.temp_count(), 0);

    fixture.write("keep = true\n");
    let changed =
        race(WritePhase::Precommit, "keep = true\n", Some(backup.clone()));
    assert!(fixture.upsert("owned = true\n").is_err());
    assert!(changed.get());
    assert_eq!(fixture.read(), "keep = true\n");
    assert_eq!(fixture.temp_count(), 0);
    fs::remove_file(backup).unwrap();
}

// C: config_toml_missing_target_race_does_not_replace_winner
#[test]
fn missing_target_race_does_not_replace_winner() {
    let fixture = Fixture::new();
    let raced = race(WritePhase::Prepublish, "winner = true\n", None);
    assert!(fixture.upsert("owned = true\n").is_err());
    assert!(raced.get());
    assert_eq!(fixture.read(), "winner = true\n");
    assert_eq!(fixture.temp_count(), 0);
}

// C: config_toml_existing_target_swap_after_check_preserves_winner
#[test]
fn existing_target_swap_after_check_preserves_winner() {
    let fixture = Fixture::new();
    let backup = fixture.sibling("original.toml");
    fixture.write("keep = true\n");
    let raced = race(
        WritePhase::Prepublish,
        "winner = true\n",
        Some(backup.clone()),
    );
    assert!(fixture.upsert("owned = true\n").is_err());
    assert!(raced.get());
    assert_eq!(fixture.read(), "winner = true\n");
    assert_eq!(fixture.temp_count(), 0);
    fs::remove_file(backup).unwrap();
}

// C: config_toml_rejects_non_regular_path
#[test]
fn rejects_non_regular_path() {
    let fixture = Fixture::new();
    fs::create_dir(&fixture.path).unwrap();
    assert!(fixture.upsert("owned = true\n").is_err());
    assert_eq!(fixture.temp_count(), 0);
}

// C: config_toml_rejects_symlink_hardlink_and_preserves_metadata
#[cfg(unix)]
#[test]
fn rejects_symlink_hardlink_and_preserves_metadata() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    use crate::clients::{
        config_edit_path_follow_add_root, config_edit_path_follow_clear,
        set_invoking_uid_for_test,
    };

    let fixture = Fixture::new();
    let target = fixture.sibling("target.toml");
    let alias = fixture.sibling("alias.toml");
    fs::write(&target, "target = true\n").unwrap();
    symlink(&target, &fixture.path).unwrap();
    // A link another user owns (the seam moves the observer) is refused.
    config_edit_path_follow_add_root(&fixture.dir).unwrap();
    // SAFETY: geteuid has no preconditions.
    set_invoking_uid_for_test(Some(unsafe { libc::geteuid() } + 1));
    let foreign = fixture.upsert("owned = true\n");
    set_invoking_uid_for_test(None);
    config_edit_path_follow_clear();
    assert!(foreign.is_err());
    assert!(
        fs::symlink_metadata(&fixture.path)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(read(&target), "target = true\n");
    fs::remove_file(&fixture.path).unwrap();

    fixture.write("shared = true\n");
    fs::hard_link(&fixture.path, &alias).unwrap();
    assert!(fixture.upsert("owned = true\n").is_err());
    assert_eq!(read(&alias), "shared = true\n");
    fs::remove_file(&alias).unwrap();

    let chmod = |mode| {
        fs::set_permissions(&fixture.path, fs::Permissions::from_mode(mode))
            .unwrap()
    };
    chmod(0o4755);
    // Some sandboxed filesystems clear set-id bits while chmod succeeds.
    if fs::metadata(&fixture.path).unwrap().mode() & 0o4000 != 0 {
        assert!(fixture.upsert("owned = true\n").is_err());
    }
    chmod(0o640);
    let before = fs::metadata(&fixture.path).unwrap();
    fixture.upsert("owned = true\n").unwrap();
    let after = fs::metadata(&fixture.path).unwrap();
    assert_eq!(after.uid(), before.uid());
    assert_eq!(after.gid(), before.gid());
    assert_eq!(after.mode() & 0o7777, before.mode() & 0o7777);
}

// C: config_toml_follows_user_owned_symlink_in_place
#[cfg(unix)]
#[test]
fn follows_user_owned_symlink_in_place() {
    use crate::clients::{
        config_edit_path_follow_add_root, config_edit_path_follow_clear,
    };

    let fixture = Fixture::new();
    let target = fixture.sibling("target.toml");
    let control = fixture.sibling("control.toml");
    fs::write(&target, "target = true\n").unwrap();
    fs::write(&control, "target = true\n").unwrap();
    std::os::unix::fs::symlink("target.toml", &fixture.path).unwrap();
    config_edit_path_follow_add_root(&fixture.dir).unwrap();
    let is_link = || {
        fs::symlink_metadata(&fixture.path)
            .unwrap()
            .file_type()
            .is_symlink()
    };

    fixture.upsert("owned = true\n").unwrap();
    upsert_managed_block(&control, BEGIN, END, "owned = true\n").unwrap();
    assert!(is_link());
    assert_eq!(read(&target), read(&control));
    assert!(read(&target).contains("owned = true"));

    let through = fixture.remove();
    let plain = remove_managed_block(&control, BEGIN, END);
    config_edit_path_follow_clear();
    through.unwrap();
    plain.unwrap();
    assert!(is_link());
    assert_eq!(read(&target), read(&control));
    assert!(!read(&target).contains("owned = true"));
    assert_eq!(fixture.temp_count(), 0);
}

// C: config_toml_managed_markers_ignore_multiline_strings
#[test]
fn managed_markers_ignore_multiline_strings() {
    let fixture = Fixture::new();
    let original = concat!(
        "basic = \"\"\"\n",
        "# BEGIN codebase-memory-mcp\n",
        "# END codebase-memory-mcp\n",
        "\"\"\"\n",
        "literal = '''\n",
        "# BEGIN codebase-memory-mcp\n",
        "# END codebase-memory-mcp\n",
        "'''\n",
    );
    fixture.write(original);
    fixture.upsert("owned = true\n").unwrap();
    let actual = fixture.read();
    assert_eq!(count(&actual, BEGIN), 3);
    assert_eq!(count(&actual, END), 3);
    assert!(actual.contains("owned = true"));
    fixture.remove().unwrap();
    assert_eq!(fixture.read(), original);
}

// C: config_toml_managed_rejects_marker_in_block_and_unclosed_multiline
#[test]
fn managed_rejects_marker_in_block_and_unclosed_multiline() {
    let fixture = Fixture::new();
    fixture.managed_upsert_fails_unchanged(
        "keep = true\n",
        "value = true\n# END codebase-memory-mcp\n",
    );
    fixture.managed_upsert_fails_unchanged(
        "description = \"\"\"\n# BEGIN codebase-memory-mcp\n",
        "owned = true\n",
    );
}

// C: config_toml_codex_semantic_conflicts_fail_closed
#[test]
fn codex_semantic_conflicts_fail_closed() {
    let fixture = Fixture::new();
    let block = "[mcp_servers.codebase-memory-mcp]\ncommand = \"new\"\n";
    for conflict in [
        "[mcp_servers.\"codebase-memory-mcp\"]\ncommand = \"old\"\n",
        "[\"mcp_servers\".'codebase-memory-mcp']\ncommand = \"old\"\n",
        "mcp_servers.\"codebase-memory-mcp\".command = \"old\"\n",
        "[mcp_servers]\n\"codebase-memory-mcp\".command = \"old\"\n",
        concat!(
            "[mcp_servers.codebase-memory-mcp]\ncommand = \"one\"\n",
            "[mcp_servers.\"codebase-memory-mcp\"]\ncommand = \"two\"\n",
        ),
    ] {
        fixture.managed_upsert_fails_unchanged(conflict, block);
    }
}

// C: config_toml_vibe_body_validation_fail_closed
// The C case used the merging upsert, which only the C ABI reached. The
// exact-body install runs the same body validation.
#[test]
fn vibe_body_validation_fail_closed() {
    let fixture = Fixture::new();
    for body in [
        "command = \"missing identity\"\n",
        "name = \"wrong\"\ncommand = \"x\"\n",
        "name = \"codebase-memory-mcp\"\nname = \"codebase-memory-mcp\"\n",
        "name = \"codebase-memory-mcp\"\n[evil]\npwned = true\n",
        "name = \"codebase-memory-mcp\"\n[[evil]]\npwned = true\n",
        "name = \"codebase-memory-mcp\"\ncommand.value = \"x\"\n",
        "name = \"codebase-memory-mcp\"\ndescription = \"\"\"ambiguous\"\"\"\n",
        "name = \"codebase-memory-mcp\"\nthis is not an assignment\n",
    ] {
        fixture.owned_upsert_fails_unchanged("keep = true\n", body);
    }
}

// C: config_toml_target_table_rejects_significant_nonassignments_byte_identically
// Through the exact-body install and removal, which share the table scan
// with the merging forms the C case called.
#[test]
fn target_table_rejects_significant_nonassignments_byte_identically() {
    let fixture = Fixture::new();
    for malformed in [
        concat!(
            "[[mcp_servers]]\n",
            "name = \"codebase-memory-mcp\"\n",
            "this is not an assignment\n",
            "command = \"winner\"\n",
        ),
        concat!(
            "[[mcp_servers]]\n",
            "name = \"codebase-memory-mcp\"\n",
            "command \"missing equals\"\n",
        ),
        concat!(
            "[[mcp_servers]]\n",
            "name = \"codebase-memory-mcp\"\n",
            "@invalid\n",
        ),
    ] {
        fixture.owned_upsert_fails_unchanged(malformed, BODY);
        assert!(fixture.remove_owned(BODY).is_err());
        assert_eq!(fixture.read(), malformed);
    }

    let malformed_regular = concat!(
        "[mcp_servers.codebase-memory-mcp]\n",
        "command = \"winner\"\n",
        "this is not an assignment\n",
        "[unrelated]\n",
        "keep = true\n",
    );
    fixture.write(malformed_regular);
    assert!(fixture.remove_legacy().is_err());
    assert_eq!(fixture.read(), malformed_regular);
}

// C: config_toml_legacy_remove_reports_foreign_table_without_mutation
#[test]
fn legacy_remove_reports_foreign_table_without_mutation() {
    let fixture = Fixture::new();
    let foreign = concat!(
        "theme = \"dark\"\n",
        "[mcp_servers.codebase-memory-mcp]\n",
        "command = \"/opt/user-tool\"\n",
        "args = []\n",
        "user_field = true\n",
    );
    fixture.write(foreign);
    assert_eq!(fixture.remove_legacy().unwrap(), OwnedEdit::Foreign);
    assert_eq!(fixture.read(), foreign);
}

// C: config_toml_legacy_remove_adopts_owned_env_vars_only
#[test]
fn legacy_remove_adopts_owned_env_vars_only() {
    let fixture = Fixture::new();
    fixture.write(concat!(
        "theme = \"dark\"\n",
        "[mcp_servers.codebase-memory-mcp]\n",
        "command = 'C:\\cbm\\codebase-memory-mcp.exe'\n",
        "env_vars = [\"CBM_CACHE_DIR\"]\n",
        "\n",
        "[tui]\n",
        "keep = true\n",
    ));
    assert_eq!(fixture.remove_legacy().unwrap(), OwnedEdit::Done);
    assert_eq!(fixture.read(), "theme = \"dark\"\n[tui]\nkeep = true\n");

    let foreign = concat!(
        "[mcp_servers.codebase-memory-mcp]\n",
        "command = \"/opt/codebase-memory-mcp\"\n",
        "env_vars = [\"CBM_CACHE_DIR\", \"HOME\"]\n",
    );
    fixture.write(foreign);
    assert_eq!(fixture.remove_legacy().unwrap(), OwnedEdit::Foreign);
    assert_eq!(fixture.read(), foreign);
}

// C: config_toml_vibe_non_array_and_dotted_conflicts_fail_closed
// Through the exact-body install, which shares the conflict scan with the
// merging upsert the C case called.
#[test]
fn vibe_non_array_and_dotted_conflicts_fail_closed() {
    let fixture = Fixture::new();
    for conflict in [
        "[mcp_servers]\nenabled = true\n",
        "[\"mcp_servers\"]\nenabled = true\n",
        "mcp_servers = []\n",
        "mcp_servers.child = {}\n",
        "[mcp_servers.child]\nenabled = true\n",
        "[[mcp_servers.child]]\nname = \"nested\"\n",
    ] {
        fixture.owned_upsert_fails_unchanged(conflict, BODY);
    }
}

// C: config_toml_preserves_bom_crlf_and_handles_no_final_newline
// Not ported: the merge of a body into an existing BOM and CRLF table, which
// only the C ABI reached. The insert after a document without a final
// newline runs through the exact-body install.
#[test]
fn preserves_bom_crlf_and_handles_no_final_newline() {
    let fixture = Fixture::new();
    fixture.write("\u{feff}keep = true\r\n");
    fixture.upsert("owned = true\n").unwrap();
    let actual = fixture.read();
    assert!(actual.starts_with('\u{feff}'));
    assert!(actual.contains("keep = true\r\n"));
    assert!(actual.contains("# BEGIN codebase-memory-mcp\r\nowned = true\r\n"));
    fixture.upsert("owned = true\n").unwrap();
    assert_eq!(count(&fixture.read(), BEGIN), 1);
    fixture.remove().unwrap();
    assert_eq!(fixture.read(), "\u{feff}keep = true\r\n");

    fixture.write(concat!(
        "\u{feff}# BEGIN codebase-memory-mcp\r\n",
        "old = true\r\n",
        "# END codebase-memory-mcp\r\n",
    ));
    fixture.upsert("new = true\n").unwrap();
    let actual = fixture.read();
    assert!(actual.starts_with("\u{feff}# BEGIN"));
    assert_eq!(count(&actual, BEGIN), 1);
    assert!(actual.contains("new = true\r\n"));
    fixture.remove().unwrap();
    assert_eq!(fixture.read(), "\u{feff}");

    fixture.write("keep = true");
    assert_eq!(fixture.upsert_owned(BODY).unwrap(), OwnedEdit::Done);
    assert!(fixture.read().contains("keep = true\n\n[[mcp_servers]]\n"));
}

// C: config_toml_rejects_oversized_input_file
#[test]
fn rejects_oversized_input_file() {
    let fixture = Fixture::new();
    fs::write(&fixture.path, vec![b'#'; 16 * 1024 * 1024 + 4096]).unwrap();
    assert!(fixture.remove().is_err());
}

// C: config_toml_escape_windows_path_quotes
#[test]
fn escape_windows_path_quotes() {
    assert_eq!(
        escape_basic_string("C:\\Users\\Jane\\tool \"quoted\"", 256).unwrap(),
        "C:\\\\Users\\\\Jane\\\\tool \\\"quoted\\\""
    );
}

// C: config_toml_escape_newlines_controls
// Not ported: the NULL input and NULL output arguments of the C entry point.
#[test]
fn escape_newlines_controls() {
    assert_eq!(
        escape_basic_string("line1\nline2\t\r\u{8}\u{c}\u{1}", 256).unwrap(),
        "line1\\nline2\\t\\r\\b\\f\\u0001"
    );
    assert!(escape_basic_string("overflow", 4).is_err());

    // A failed escape leaves an empty C string in the buffer.
    let mut too_small = *b"bad\0";
    assert!(escape_basic(b"overflow", &mut too_small).is_err());
    assert_eq!(too_small[0], 0);
    let mut escaped = [b'x'; 256];
    assert!(escape_basic(&[0xff], &mut escaped).is_err());
    assert_eq!(escaped[0], 0);
}

// C: config_toml_managed_fresh_missing_file
#[test]
fn managed_fresh_missing_file() {
    let fixture = Fixture::new();
    fixture.upsert("enabled = true\n").unwrap();
    assert_eq!(
        fixture.read(),
        concat!(
            "# BEGIN codebase-memory-mcp\n",
            "enabled = true\n",
            "# END codebase-memory-mcp\n",
        )
    );
}

// C: config_toml_managed_replace_preserves_unrelated
#[test]
fn managed_replace_preserves_unrelated() {
    let fixture = Fixture::new();
    fixture.write(concat!(
        "title = \"keep\"\n",
        "# BEGIN codebase-memory-mcp\n",
        "old = true\n",
        "# END codebase-memory-mcp\n",
        "tail = \"keep\"\n",
    ));
    fixture.upsert("new = \"value\"").unwrap();
    assert_eq!(
        fixture.read(),
        concat!(
            "title = \"keep\"\n",
            "# BEGIN codebase-memory-mcp\n",
            "new = \"value\"\n",
            "# END codebase-memory-mcp\n",
            "tail = \"keep\"\n",
        )
    );
}

// C: config_toml_managed_remove
#[test]
fn managed_remove() {
    let fixture = Fixture::new();
    fixture.write(concat!(
        "before = true\n",
        "# BEGIN codebase-memory-mcp\n",
        "owned = true\n",
        "# END codebase-memory-mcp\n",
        "after = true\n",
    ));
    fixture.remove().unwrap();
    assert_eq!(fixture.read(), "before = true\nafter = true\n");
    fixture.remove().unwrap();
}

// C: config_toml_managed_idempotent
#[test]
fn managed_idempotent() {
    let fixture = Fixture::new();
    fixture.write("keep = true\n");
    fixture.upsert("owned = true\n").unwrap();
    let first = fixture.read();
    fixture.upsert("owned = true\n").unwrap();
    let second = fixture.read();
    assert_eq!(first, second);
    assert_eq!(count(&second, BEGIN), 1);
}

// C: config_toml_managed_unbalanced_duplicate_fail_closed
#[test]
fn managed_unbalanced_duplicate_fail_closed() {
    let fixture = Fixture::new();
    fixture.managed_upsert_fails_unchanged(
        concat!(
            "keep = true\n",
            "# BEGIN codebase-memory-mcp\n",
            "owned = true\n",
        ),
        "new = true\n",
    );

    let duplicate = concat!(
        "# BEGIN codebase-memory-mcp\n",
        "one = true\n",
        "# END codebase-memory-mcp\n",
        "# BEGIN codebase-memory-mcp\n",
        "two = true\n",
        "# END codebase-memory-mcp\n",
    );
    fixture.write(duplicate);
    assert!(fixture.remove().is_err());
    assert_eq!(fixture.read(), duplicate);
}

// Unique-Divine/jiyuu#2228: the region between the managed markers is not only
// ours. Codex Desktop appended its tables below a block that ended
// config.toml, so they sat inside the markers and the next install deleted
// them.
const MCP_BEGIN: &str = "# >>> codebase-memory-mcp MCP >>>";
const MCP_END: &str = "# <<< codebase-memory-mcp MCP <<<";
const MCP_DECLARATION: &str = "[mcp_servers.codebase-memory-mcp]\n";

macro_rules! mcp_begin_line {
    () => {
        "# >>> codebase-memory-mcp MCP >>>\n"
    };
}
macro_rules! mcp_end_line {
    () => {
        "# <<< codebase-memory-mcp MCP <<<\n"
    };
}
macro_rules! mcp_prefix {
    () => {
        concat!(
            "model = \"gpt-5\"\n\n[mcp_servers.codegraph]\ncommand = \"codegraph\"\n",
            "args = [\"serve\", \"--mcp\"]\n",
        )
    };
}
// The 0.10.4 shape of our block: no env_vars yet.
macro_rules! mcp_old_table {
    () => {
        "[mcp_servers.codebase-memory-mcp]\ncommand = \"/old/codebase-memory-mcp\"\nargs = []\n"
    };
}
macro_rules! mcp_new_table {
    () => {
        concat!(
            "[mcp_servers.codebase-memory-mcp]\ncommand = \"/new/codebase-memory-mcp\"\nargs = []\n",
            "env_vars = [\"CBM_CACHE_DIR\", \"CBM_RUNTIME_DIR\"]\n",
        )
    };
}
macro_rules! mcp_user_lines {
    () => {
        "# raised for a 1.5 GB index\nstartup_timeout_sec = 90\n"
    };
}
macro_rules! mcp_foreign {
    () => {
        concat!(
            "[mcp_servers.node_repl]\nargs = []\n",
            "command = \"/Applications/ChatGPT.app/Contents/Resources/cua_node/bin/node_repl\"\n",
            "startup_timeout_sec = 120\n\n",
            "[mcp_servers.node_repl.env]\nNODE_REPL_NATIVE_PIPE_CONNECT_TIMEOUT_MS = \"5000\"\n\n",
            "[desktop]\nfollowUpQueueMode = \"steer\"\n\n",
            "[marketplaces.openai-codex]\nsource_type = \"git\"\n",
            "source = \"https://github.com/openai/codex-plugin-cc.git\"\n",
        )
    };
}
const MCP_NEW_TABLE: &str = mcp_new_table!();
const MCP_ISSUE2228: &str = concat!(
    mcp_prefix!(),
    mcp_begin_line!(),
    mcp_old_table!(),
    mcp_user_lines!(),
    "\n",
    mcp_foreign!(),
    mcp_end_line!(),
);
const MCP_LEAD_AND_CHILD: &str = concat!(
    mcp_prefix!(),
    mcp_begin_line!(),
    "# pinned by hand\n",
    mcp_old_table!(),
    "\n[mcp_servers.codebase-memory-mcp.env]\nRUST_LOG = \"warn\"\n\n",
    "[notice]\nhide_full_access_warning = true\n",
    mcp_end_line!(),
    "\n[profiles.fast]\nmodel = \"o4-mini\"\n",
);

fn upsert_mcp(fixture: &Fixture) -> Result<()> {
    upsert_managed_block(&fixture.path, MCP_BEGIN, MCP_END, MCP_NEW_TABLE)
}

fn remove_mcp_owned(fixture: &Fixture) -> Result<()> {
    remove_managed_block_owned(
        &fixture.path,
        MCP_BEGIN,
        MCP_END,
        MCP_DECLARATION,
    )
}

// C: config_toml_managed_keeps_foreign_tables_and_user_keys_issue2228
#[test]
fn managed_keeps_foreign_tables_and_user_keys_issue2228() {
    let fixture = Fixture::new();
    // Our table takes the current shape and keeps the user's comment and
    // key. The foreign tables move, in order, to just after the block.
    let expected = concat!(
        mcp_prefix!(),
        mcp_begin_line!(),
        mcp_new_table!(),
        mcp_user_lines!(),
        mcp_end_line!(),
        mcp_foreign!(),
    );
    fixture.write(MCP_ISSUE2228);
    for _ in 0..2 {
        upsert_mcp(&fixture).unwrap();
        assert_eq!(fixture.read(), expected);
    }
}

// C: config_toml_managed_control_without_foreign_content_issue2228
#[test]
fn managed_control_without_foreign_content_issue2228() {
    let fixture = Fixture::new();
    let current = concat!(
        mcp_prefix!(),
        mcp_begin_line!(),
        mcp_new_table!(),
        mcp_end_line!(),
        "\n[profiles.fast]\nmodel = \"o4-mini\"\n",
    );
    let old = concat!(
        mcp_prefix!(),
        mcp_begin_line!(),
        mcp_old_table!(),
        mcp_end_line!(),
        "\n[profiles.fast]\nmodel = \"o4-mini\"\n",
    );
    for original in [current, old] {
        fixture.write(original);
        upsert_mcp(&fixture).unwrap();
        assert_eq!(fixture.read(), current);
    }
}

// C: config_toml_managed_keeps_lead_and_owned_subtable_issue2228
#[test]
fn managed_keeps_lead_and_owned_subtable_issue2228() {
    let fixture = Fixture::new();
    // The comment above our header moves above the block. The sub-table of
    // our table stays inside it.
    let expected = concat!(
        mcp_prefix!(),
        "# pinned by hand\n",
        mcp_begin_line!(),
        mcp_new_table!(),
        "[mcp_servers.codebase-memory-mcp.env]\nRUST_LOG = \"warn\"\n\n",
        mcp_end_line!(),
        "[notice]\nhide_full_access_warning = true\n",
        "\n[profiles.fast]\nmodel = \"o4-mini\"\n",
    );
    fixture.write(MCP_LEAD_AND_CHILD);
    for _ in 0..2 {
        upsert_mcp(&fixture).unwrap();
        assert_eq!(fixture.read(), expected);
    }
}

// C: config_toml_managed_ambiguous_foreign_content_fails_closed_issue2228
#[test]
fn managed_ambiguous_foreign_content_fails_closed_issue2228() {
    let fixture = Fixture::new();
    let hook = concat!(
        "[[hooks]]\nevent = \"UserPromptSubmit\"\n",
        "command = \"cbm hook-augment --dialect kimi\"\ntimeout = 5\n",
    );
    // A second [[hooks]] element we did not declare.
    let extra_element = concat!(
        "# BEGIN codebase-memory-mcp\n",
        "[[hooks]]\nevent = \"UserPromptSubmit\"\n",
        "command = \"cbm hook-augment --dialect kimi\"\ntimeout = 5\n\n",
        "[[hooks]]\nevent = \"Stop\"\ncommand = \"notify-send done\"\n",
        "# END codebase-memory-mcp\n",
    );
    // A move that would hand the keys below the block to another table.
    let rescoped_tail = concat!(
        "# BEGIN codebase-memory-mcp\n",
        "[notice]\nhide_full_access_warning = true\n\n",
        "[[hooks]]\nevent = \"UserPromptSubmit\"\n",
        "command = \"cbm hook-augment --dialect kimi\"\ntimeout = 5\n",
        "# END codebase-memory-mcp\n",
        "matcher = \"user\"\n",
    );
    fixture.managed_upsert_fails_unchanged(extra_element, hook);
    fixture.managed_upsert_fails_unchanged(rescoped_tail, hook);
}

// C: config_toml_managed_remove_owned_keeps_foreign_content_issue2228
#[test]
fn managed_remove_owned_keeps_foreign_content_issue2228() {
    let fixture = Fixture::new();
    fixture.write(MCP_ISSUE2228);
    remove_mcp_owned(&fixture).unwrap();
    assert_eq!(fixture.read(), concat!(mcp_prefix!(), mcp_foreign!()));

    fixture.write(MCP_LEAD_AND_CHILD);
    remove_mcp_owned(&fixture).unwrap();
    assert_eq!(
        fixture.read(),
        concat!(
            mcp_prefix!(),
            "# pinned by hand\n",
            "[notice]\nhide_full_access_warning = true\n",
            "\n[profiles.fast]\nmodel = \"o4-mini\"\n",
        )
    );

    let extra_element = concat!(
        "keep = true\n# BEGIN codebase-memory-mcp\n",
        "[[hooks]]\nevent = \"UserPromptSubmit\"\n\n",
        "[[hooks]]\nevent = \"Stop\"\n",
        "# END codebase-memory-mcp\n",
    );
    fixture.write(extra_element);
    assert!(
        remove_managed_block_owned(&fixture.path, BEGIN, END, "[[hooks]]\n")
            .is_err()
    );
    assert_eq!(fixture.read(), extra_element);
}

// C: config_toml_vibe_insert_among_other_tables
// Through the exact-body install, which appends a missing table the same way
// as the merging upsert the C case called.
#[test]
fn vibe_insert_among_other_tables() {
    let fixture = Fixture::new();
    let original = concat!(
        "# global comment\n",
        "[settings]\n",
        "theme = \"dark\"\n\n",
        "[[mcp_servers]]\n",
        "name = \"other-server\"\n",
        "command = \"other\"\n",
    );
    fixture.write(original);
    assert_eq!(fixture.upsert_owned(BODY).unwrap(), OwnedEdit::Done);
    assert_eq!(
        fixture.read(),
        format!(
            "{original}\n[[mcp_servers]]\nname = \"codebase-memory-mcp\"\n\
             command = \"codebase-memory-mcp\"\n"
        )
    );
}

const CANONICAL: &str = concat!(
    "name = \"codebase-memory-mcp\"\n",
    "transport = \"stdio\"\n",
    "command = \"/opt/codebase-memory-mcp\"\n",
    "args = []\n",
);

// C: config_toml_vibe_owned_table_installs_idempotently_and_removes_exact_state
#[test]
fn vibe_owned_table_installs_idempotently_and_removes_exact_state() {
    let fixture = Fixture::new();
    let installed = format!("[[mcp_servers]]\n{CANONICAL}");
    for _ in 0..2 {
        assert_eq!(fixture.upsert_owned(CANONICAL).unwrap(), OwnedEdit::Done);
        assert_eq!(fixture.read(), installed);
    }
    assert_eq!(fixture.remove_owned(CANONICAL).unwrap(), OwnedEdit::Done);
    assert_eq!(fixture.read(), "");
}

// C: config_toml_vibe_owned_table_preserves_foreign_same_name_state
#[test]
fn vibe_owned_table_preserves_foreign_same_name_state() {
    let fixture = Fixture::new();
    for foreign in [
        concat!(
            "# user-owned Vibe server\n",
            "[[mcp_servers]]\n",
            "name = \"codebase-memory-mcp\"\n",
            "transport = \"stdio\"\n",
            "command = \"/opt/user-owned-mcp\"\n",
            "args = [\"--custom\"]\n",
        ),
        concat!(
            "[[mcp_servers]]\n",
            "name = \"codebase-memory-mcp\"\n",
            "transport = \"stdio\"\n",
            "command = \"/opt/codebase-memory-mcp\"\n",
            "args = []\n",
            "startup_timeout_sec = 45\n",
        ),
    ] {
        fixture.write(foreign);
        assert_eq!(fixture.upsert_owned(CANONICAL).unwrap(), OwnedEdit::Foreign);
        assert_eq!(fixture.read(), foreign);
        assert_eq!(fixture.remove_owned(CANONICAL).unwrap(), OwnedEdit::Foreign);
        assert_eq!(fixture.read(), foreign);
    }
}

const OWNED_BODY: &str = "name = \"codebase-memory-mcp\"\ncommand = \"owned\"\n";

// The four removal cases below ran the unconditional removal in C, which
// only the C ABI reached. The exact-body removal cuts the same range when
// the body matches.

// C: config_toml_vibe_remove_first_target
#[test]
fn vibe_remove_first_target() {
    let fixture = Fixture::new();
    fixture.write(concat!(
        "[[mcp_servers]]\n",
        "name = \"codebase-memory-mcp\"\n",
        "command = \"owned\"\n\n",
        "[[mcp_servers]]\n",
        "name = \"other\"\n",
        "command = \"keep\"\n",
    ));
    assert_eq!(fixture.remove_owned(OWNED_BODY).unwrap(), OwnedEdit::Done);
    let actual = fixture.read();
    assert!(!actual.contains("command = \"owned\""));
    assert!(actual.contains("name = \"other\""));
    assert_eq!(count(&actual, "[[mcp_servers]]"), 1);
}

// C: config_toml_vibe_remove_middle_target
#[test]
fn vibe_remove_middle_target() {
    let fixture = Fixture::new();
    fixture.write(concat!(
        "[[mcp_servers]]\n",
        "name = \"first\"\n\n",
        "[[mcp_servers]]\n",
        "name = \"codebase-memory-mcp\"\n",
        "command = \"owned\"\n\n",
        "[[mcp_servers]]\n",
        "name = \"last\"\n",
    ));
    assert_eq!(fixture.remove_owned(OWNED_BODY).unwrap(), OwnedEdit::Done);
    let actual = fixture.read();
    assert!(actual.contains("name = \"first\""));
    assert!(actual.contains("name = \"last\""));
    assert!(!actual.contains(IDENTITY));
    assert_eq!(count(&actual, "[[mcp_servers]]"), 2);
}

// C: config_toml_vibe_remove_last_target
#[test]
fn vibe_remove_last_target() {
    let fixture = Fixture::new();
    fixture.write(concat!(
        "[[mcp_servers]]\n",
        "name = \"other\"\n\n",
        "[[mcp_servers]]\n",
        "name = \"codebase-memory-mcp\"\n",
    ));
    assert_eq!(
        fixture
            .remove_owned("name = \"codebase-memory-mcp\"\n")
            .unwrap(),
        OwnedEdit::Done
    );
    let actual = fixture.read();
    assert!(actual.contains("name = \"other\""));
    assert!(!actual.contains(IDENTITY));
    assert_eq!(count(&actual, "[[mcp_servers]]"), 1);
}

// C: config_toml_vibe_remove_only_target
#[test]
fn vibe_remove_only_target() {
    let fixture = Fixture::new();
    fixture.write(concat!(
        "[[mcp_servers]]\n",
        "name = \"codebase-memory-mcp\"\n",
        "command = \"owned\"\n",
    ));
    assert_eq!(fixture.remove_owned(OWNED_BODY).unwrap(), OwnedEdit::Done);
    assert_eq!(fixture.read(), "");
}

// C: config_toml_vibe_literal_and_basic_identity
// The C case removed and merged these tables unconditionally, which only the
// C ABI reached. Here the exact-body install shows the identity is decoded:
// it finds the table and reports it as foreign instead of adding a second.
#[test]
fn vibe_literal_and_basic_identity() {
    let fixture = Fixture::new();
    for original in [
        concat!(
            "[[mcp_servers]]\n",
            "name = 'codebase-memory-mcp' # literal\n",
            "command = 'owned'\n",
        ),
        concat!(
            "[[mcp_servers]]\n",
            "name = \"codebase-memory-\\u006dcp\" # basic\n",
            "command = \"old\"\n",
        ),
    ] {
        fixture.write(original);
        assert_eq!(fixture.upsert_owned(BODY).unwrap(), OwnedEdit::Foreign);
        assert_eq!(fixture.read(), original);
    }
}

// C: config_toml_vibe_duplicate_target_fail_closed
// Through the exact-body install, which shares the duplicate check.
#[test]
fn vibe_duplicate_target_fail_closed() {
    let fixture = Fixture::new();
    fixture.owned_upsert_fails_unchanged(
        concat!(
            "# preserve exactly\n",
            "[[mcp_servers]]\n",
            "name = \"codebase-memory-mcp\"\n",
            "command = \"first\"\n\n",
            "[[mcp_servers]]\n",
            "name = 'codebase-memory-mcp'\n",
            "command = 'second'\n",
        ),
        BODY,
    );
}

// C: config_toml_vibe_ambiguous_target_fail_closed
// Through the exact-body removal and install, which share the table scan.
#[test]
fn vibe_ambiguous_target_fail_closed() {
    let fixture = Fixture::new();
    let ambiguous = "[[mcp_servers]]\ncommand = \"missing-name\"\n";
    fixture.write(ambiguous);
    assert!(fixture.remove_owned(BODY).is_err());
    assert_eq!(fixture.read(), ambiguous);

    // The identity inside a multiline string names no table.
    fixture.write(concat!(
        "[[mcp_servers]]\n",
        "description = \"\"\"\n",
        "name = \"codebase-memory-mcp\"\n",
        "\"\"\"\n",
        "name = \"other\"\n",
    ));
    assert_eq!(fixture.upsert_owned(BODY).unwrap(), OwnedEdit::Done);
    let actual = fixture.read();
    assert!(actual.contains("description = \"\"\""));
    assert!(actual.contains("name = \"other\""));
    assert!(actual.contains("name = \"codebase-memory-mcp\""));
    assert_eq!(count(&actual, "[[mcp_servers]]"), 2);
}

// C: config_toml_codex_reconciles_minimal_owned_forms
#[test]
fn codex_reconciles_minimal_owned_forms() {
    let fixture = Fixture::new();
    fixture.codex(true, true).unwrap();
    assert!(!Path::new(&fixture.path).exists());
    fixture.codex(true, false).unwrap();
    assert!(fixture.read().contains(CODEX_BEGIN));
    fixture.codex(false, false).unwrap();

    let fixtures = [
        concat!(
            "[hooks]\nSessionStart = [{ matcher = \"startup|resume|clear|compact\", hooks = ",
            "[{ type = \"command\", command = 'echo \"Code discovery: prefer ",
            "codebase-memory-mcp\"' }] }]\n",
        ),
        concat!(
            "\"hooks\" . 'SessionStart' = [ {matcher='startup|resume|clear|compact', ",
            "hooks=[{type='command', command='/opt/codebase-memory-mcp hook-augment', ",
            "command_windows='& C:\\\\bin\\\\codebase-memory-mcp.exe hook-augment',timeout=5}]} ]\n",
        ),
    ];
    for original in fixtures {
        fixture.write(original);
        fixture.codex(true, true).unwrap();
        assert_eq!(fixture.read(), original);
        fixture.codex(true, false).unwrap();
        let upgraded = fixture.read();
        assert!(!upgraded.contains("SessionStart = ["));
        assert_eq!(count(&upgraded, CODEX_BEGIN), 1);
        fixture.codex(true, false).unwrap();
        assert_eq!(fixture.read(), upgraded);
        fixture.codex(false, false).unwrap();
        assert!(!fixture.read().contains("hook-augment"));
    }

    fixture.write(CODEX_BLOCK);
    fixture.codex(true, false).unwrap();
    let actual = fixture.read();
    assert_eq!(count(&actual, CODEX_BEGIN), 1);
    assert_eq!(count(&actual, "[[hooks.SessionStart]]"), 1);

    fixture.write(&format!(
        "{}{CODEX_BEGIN}\n{CODEX_BLOCK}{CODEX_END}\nkeep = true\n",
        fixtures[0]
    ));
    fixture.codex(true, false).unwrap();
    let actual = fixture.read();
    assert!(!actual.contains("SessionStart = ["));
    assert_eq!(count(&actual, CODEX_BEGIN), 1);
    assert!(actual.contains("keep = true"));
}

// C: config_toml_codex_accepts_v0102_managed_windows_crlf
// Unique-Divine/jiyuu#1633: keep this fixture literal. It is the managed
// block the v0.10.2 release wrote, with that release's POSIX and PowerShell
// command builders.
#[test]
fn codex_accepts_v0102_managed_windows_crlf() {
    let command = concat!(
        "'C:\\Users\\Example\\AppData\\Local\\Programs\\codebase-memory-mcp\\",
        "codebase-memory-mcp.exe' hook-augment",
    );
    let windows = concat!(
        "& 'C:\\Users\\Example\\AppData\\Local\\Programs\\codebase-memory-mcp\\",
        "codebase-memory-mcp.exe' hook-augment",
    );
    let original = concat!(
        "\u{feff}[mcp_servers.other]\r\n",
        "command = \"other\"\r\n",
        "keep = true\r\n",
        "# >>> codebase-memory-mcp SessionStart >>>\r\n",
        "[[hooks.SessionStart]]\r\n",
        "matcher = \"startup|resume|clear|compact\"\r\n",
        "\r\n",
        "[[hooks.SessionStart.hooks]]\r\n",
        "type = \"command\"\r\n",
        "command = \"'C:\\\\Users\\\\Example\\\\AppData\\\\Local\\\\Programs\\\\",
        "codebase-memory-mcp\\\\codebase-memory-mcp.exe' hook-augment\"\r\n",
        "command_windows = \"& 'C:\\\\Users\\\\Example\\\\AppData\\\\Local\\\\Programs\\\\",
        "codebase-memory-mcp\\\\codebase-memory-mcp.exe' hook-augment\"\r\n",
        "timeout = 5\r\n",
        "\r\n",
        "[[hooks.SubagentStart]]\r\n",
        "matcher = \"*\"\r\n",
        "\r\n",
        "[[hooks.SubagentStart.hooks]]\r\n",
        "type = \"command\"\r\n",
        "command = \"'C:\\\\Users\\\\Example\\\\AppData\\\\Local\\\\Programs\\\\",
        "codebase-memory-mcp\\\\codebase-memory-mcp.exe' hook-augment\"\r\n",
        "command_windows = \"& 'C:\\\\Users\\\\Example\\\\AppData\\\\Local\\\\Programs\\\\",
        "codebase-memory-mcp\\\\codebase-memory-mcp.exe' hook-augment\"\r\n",
        "timeout = 5\r\n",
        "# <<< codebase-memory-mcp SessionStart <<<\r\n",
    );
    let fixture = Fixture::new();
    let edit = |upsert, check_only| {
        fixture.codex_commands(command, windows, upsert, check_only)
    };
    fixture.write(original);
    edit(true, true).unwrap();
    assert_eq!(fixture.read(), original);

    // The lifecycle-only block is ours. The upsert upgrades it in place to
    // the current block, which adds PreToolUse, and keeps the BOM, CRLF and
    // the surrounding tables. A second upsert changes nothing.
    edit(true, false).unwrap();
    let upgraded = fixture.read();
    assert!(upgraded.starts_with('\u{feff}'));
    assert_eq!(count(&upgraded, CODEX_BEGIN), 1);
    assert_eq!(count(&upgraded, "[[hooks.SessionStart]]"), 1);
    assert_eq!(count(&upgraded, "[[hooks.SubagentStart]]"), 1);
    assert_eq!(count(&upgraded, "[[hooks.PreToolUse]]"), 1);
    assert!(upgraded.contains("[mcp_servers.other]"));
    assert!(upgraded.contains("keep = true"));
    assert_crlf_only(&upgraded);

    edit(true, false).unwrap();
    assert_eq!(fixture.read(), upgraded);

    edit(false, false).unwrap();
    let actual = fixture.read();
    assert!(actual.contains("[mcp_servers.other]"));
    assert!(actual.contains("keep = true"));
    assert!(!actual.contains(CODEX_BEGIN));
    assert!(!actual.contains("hook-augment"));

    let owned_line = concat!(
        "command = \"'C:\\\\Users\\\\Example\\\\AppData\\\\Local\\\\Programs\\\\",
        "codebase-memory-mcp\\\\codebase-memory-mcp.exe' hook-augment\"\r\n",
    );
    assert!(original.contains(owned_line));
    for invalid in [
        original.replacen(owned_line, "command = \"foreign\"\r\n", 1),
        original.replacen(
            "type = \"command\"\r\n",
            "type = \"command\"\r\nenabled = true\r\n",
            1,
        ),
    ] {
        fixture.write(&invalid);
        for check_only in [true, false] {
            assert_eq!(
                edit(true, check_only),
                Err(CodexHookFailure::AmbiguousOwnership)
            );
            assert_eq!(fixture.read(), invalid);
        }
    }
}

// C: config_toml_codex_rejects_ambiguous_inline_byte_identically
#[test]
fn codex_rejects_ambiguous_inline_byte_identically() {
    let fixture = Fixture::new();
    for invalid in [
        concat!(
            "[hooks]\nSessionStart = [{matcher='startup|resume|clear|compact',hooks=[{type=",
            "'command',command='codebase-memory-mcp hook-augment',command_windows=",
            "'codebase-memory-mcp hook-augment',timeout=5},{type='command',command='foreign'}]}]\n",
        ),
        concat!(
            "[hooks]\nSessionStart = [{matcher='startup|resume|clear|compact',hooks=[{type=",
            "'command',command='codebase-memory-mcp hook-augment',command_windows=",
            "'codebase-memory-mcp hook-augment',timeout=5,owner='user'}]}]\n",
        ),
        "[hooks]\nSessionStart=[]\nSessionStart=[]\n",
        "[hooks]\nSessionStart = [\n { matcher = 'startup|resume|clear|compact' }\n]\n",
        concat!(
            "[hooks]\nSessionStart = [{matcher='startup|resume|clear|compact',hooks=[{type=",
            "'command',command='echo \"Code discovery: prefer codebase-memory-mcp\"'}]}] # keep\n",
        ),
        "[hooks]\nSessionStart = [{ matcher = 'startup|resume|clear|compact'\n",
    ] {
        fixture.write(invalid);
        assert!(fixture.codex(true, true).is_err(), "{invalid}");
        assert!(fixture.codex(true, false).is_err(), "{invalid}");
        assert!(fixture.codex(false, false).is_err(), "{invalid}");
        assert_eq!(fixture.read(), invalid);
    }
}

// C: config_toml_codex_reports_stable_failure_reasons
#[test]
fn codex_reports_stable_failure_reasons() {
    let fixture = Fixture::new();
    for (content, expected, name) in [
        (
            concat!(
                "[hooks]\nSessionStart = [{ matcher = 'startup|resume|clear|compact', hooks = [",
                "{ type = 'command', command = 'codebase-memory-mcp hook-augment' }, ",
                "{ type = 'command', command = 'foreign' }] }]\n",
            ),
            CodexHookFailure::AmbiguousOwnership,
            "ambiguous_hook_ownership",
        ),
        (
            concat!(
                "[hooks]\n",
                "SessionStart = [{ matcher = 'startup|resume|clear|compact', hooks = [{ type = ",
                "'command', command = 'echo \"Code discovery: prefer codebase-memory-mcp\"' }] ",
                "}]\n",
                "SessionStart = [{ matcher = 'startup|resume|clear|compact', hooks = [{ type = ",
                "'command', command = 'echo \"Code discovery: prefer codebase-memory-mcp\"' }] ",
                "}]\n",
            ),
            CodexHookFailure::ConflictingHooks,
            "conflicting_hook_representations",
        ),
        (
            "[hooks\n",
            CodexHookFailure::MalformedConfig,
            "malformed_config",
        ),
    ] {
        fixture.write(content);
        let failure = fixture.codex(true, true).unwrap_err();
        assert_eq!(failure, expected);
        assert_eq!(codex_hook_failure_name(Some(failure)), name);
        assert_eq!(fixture.read(), content);
    }

    fixture.write("keep = true\n");
    fixture.codex(true, true).unwrap();
}

// C: config_toml_codex_accepts_quoted_binary_path_with_spaces
// Unique-Divine/jiyuu#2044: a binary under a profile with a space is
// rendered single-quoted. The hook block accepts what those writers emit and
// refuses an unquoted word that the shell would split.
#[test]
fn codex_accepts_quoted_binary_path_with_spaces() {
    let command =
        "'/Users/First Last/.local/bin/codebase-memory-mcp' hook-augment";
    let windows = concat!(
        "& 'C:/Users/First Last/AppData/Local/Programs/",
        "codebase-memory-mcp/codebase-memory-mcp.exe' ",
        "hook-augment",
    );
    let fixture = Fixture::new();
    let edit = |upsert, check_only| {
        fixture.codex_commands(command, windows, upsert, check_only)
    };
    fixture.write("keep = true\n");

    edit(true, true).unwrap();
    assert_eq!(codex_hook_failure_name(None), "none");
    edit(true, false).unwrap();
    let first = fixture.read();
    assert!(
        first
            .contains("First Last/.local/bin/codebase-memory-mcp' hook-augment")
    );

    // The written block is recognized as ours: a second upsert is a no-op.
    edit(true, false).unwrap();
    assert_eq!(fixture.read(), first);
    edit(false, false).unwrap();
    assert_eq!(fixture.read(), "keep = true\n");

    // Unquoted, the space splits the executable word.
    let failure = fixture
        .codex_commands(
            "/Users/First Last/.local/bin/codebase-memory-mcp hook-augment",
            windows,
            true,
            true,
        )
        .unwrap_err();
    assert_eq!(codex_hook_failure_name(Some(failure)), "command_render");
}

// C: config_toml_codex_preserves_bom_crlf_and_foreign_aot
#[test]
fn codex_preserves_bom_crlf_and_foreign_aot() {
    let fixture = Fixture::new();
    fixture.write(concat!(
        "\u{feff}[[hooks.SessionStart]]\r\nmatcher = \"custom\"\r\n",
        "[[hooks.SessionStart.hooks]]\r\ntype = \"command\"\r\n",
        "command = \"foreign\"\r\ntimeout = 9\r\n",
    ));
    fixture.codex(true, false).unwrap();
    let actual = fixture.read();
    assert!(actual.starts_with('\u{feff}'));
    assert!(actual.contains("command = \"foreign\""));
    assert!(
        actual.contains("\r\n# >>> codebase-memory-mcp SessionStart >>>\r\n")
    );
    assert_crlf_only(&actual);
    fixture.codex(false, false).unwrap();
    let actual = fixture.read();
    assert!(actual.contains("command = \"foreign\""));
    assert!(!actual.contains(CODEX_COMMAND));
}

// C: config_toml_remove_self_heals_orphan_closing_marker_issue1558
// Unique-Divine/jiyuu#1558: a duplicated install left a closing marker with
// no opener. We are the only writer of these markers, so removal strips the
// stray line and leaves the user's content alone.
#[test]
fn remove_self_heals_orphan_closing_marker_issue1558() {
    let fixture = Fixture::new();
    fixture.write(concat!(
        "user_key = true\n",
        "# <<< codebase-memory-mcp SessionStart <<<\n",
        "other_key = 1\n",
    ));
    remove_managed_block(&fixture.path, CODEX_BEGIN, CODEX_END).unwrap();
    assert_eq!(fixture.read(), "user_key = true\nother_key = 1\n");
}

// C: config_toml_remove_self_heals_orphan_opening_marker_issue1558
#[test]
fn remove_self_heals_orphan_opening_marker_issue1558() {
    let fixture = Fixture::new();
    fixture.write(concat!(
        "# >>> codebase-memory-mcp SessionStart >>>\n",
        "keep = true\n",
    ));
    remove_managed_block(&fixture.path, CODEX_BEGIN, CODEX_END).unwrap();
    assert_eq!(fixture.read(), "keep = true\n");
}

// C: config_toml_windows_legacy_path_byte_limits
// A line-for-line port that no Unix build compiles.
#[cfg(windows)]
#[test]
fn windows_legacy_path_byte_limits() {
    // A `\\?\` path of exactly `length` UTF-8 bytes under a new temp
    // directory. Returns the directory to remove and the path.
    fn long_path(length: usize) -> (PathBuf, String) {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "mori-toml-long-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&root).unwrap();
        let mut path =
            format!("\\\\?\\{}", root.to_str().unwrap().replace('/', "\\"));
        while length - path.len() > 220 {
            path.push('\\');
            path.push_str(&"d".repeat(195));
            fs::create_dir(&path).unwrap();
        }
        path.push('\\');
        while length - path.len() >= 2 {
            path.push('\u{e9}');
        }
        if path.len() < length {
            path.push('x');
        }
        (root, path)
    }

    let unrelated = "key = 1\n";
    let owned = "[mcp_servers.cbm]\ncommand = 'codebase-memory-mcp.exe'\n";
    let foreign = "[mcp_servers.cbm]\ncommand = 'foreign'\n";
    let managed = concat!(
        "# BEGIN codebase-memory-mcp\n",
        "[mcp_servers.cbm]\ncommand = 'foreign'\n",
        "# END codebase-memory-mcp\n",
    );
    let done = Some(OwnedEdit::Done);
    for (length, before, result, after) in [
        (4095, None, done, None),
        (4096, None, None, None),
        (4095, Some(unrelated), done, Some(unrelated)),
        (4096, Some(unrelated), None, Some(unrelated)),
        (4096, Some(managed), done, Some(managed)),
        (4096, Some(foreign), Some(OwnedEdit::Foreign), Some(foreign)),
        (4088, Some(owned), done, Some("")),
        (4089, Some(owned), None, Some(owned)),
    ] {
        let (root, path) = long_path(length);
        if let Some(before) = before {
            fs::write(&path, before).unwrap();
        }
        assert_eq!(
            remove_legacy_table(&path, "mcp_servers.cbm", BEGIN, END).ok(),
            result,
            "{length}"
        );
        match after {
            Some(after) => assert_eq!(read(&path), after),
            None => assert!(!Path::new(&path).exists()),
        }
        fs::remove_dir_all(&root).unwrap();
    }
}
