//! Converted from the C suite tests/test_config_yaml_edit.c. Each test names
//! its C case. Statuses mirror the C entry points: 0 done, 1 foreign, -1
//! refused.

use super::file::{Phase, hook};
use super::*;
use std::cell::Cell;
use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};

const OK: c_int = 0;
const FOREIGN: c_int = 1;
const ERROR: c_int = -1;

struct Fixture {
    dir: PathBuf,
    path: String,
}

impl Fixture {
    fn new(initial: Option<&str>) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mori-yaml-editor-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&dir).unwrap();
        let fixture = Self {
            path: dir.join("config.yaml").to_str().unwrap().to_owned(),
            dir,
        };
        if let Some(initial) = initial {
            fs::write(&fixture.path, initial).unwrap();
        }
        fixture
    }

    fn sibling(&self, name: &str) -> String {
        self.dir.join(name).to_str().unwrap().to_owned()
    }

    fn lock(&self) -> String {
        format!("{}.cbm-yaml.lock", self.path)
    }

    fn read(&self) -> String {
        read(&self.path)
    }

    fn temp_files(&self) -> usize {
        fs::read_dir(&self.dir)
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("config.yaml.cbm-yaml-")
            })
            .count()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn read(path: &str) -> String {
    String::from_utf8(fs::read(path).unwrap()).unwrap()
}

fn c(path: &str) -> CString {
    CString::new(path).unwrap()
}

fn status(result: Result<c_int>) -> c_int {
    result.unwrap_or(ERROR)
}

fn owned(result: Result<OwnedEdit>) -> c_int {
    match result {
        Ok(OwnedEdit::Done) => OK,
        Ok(OwnedEdit::Foreign) => FOREIGN,
        Err(()) => ERROR,
    }
}

// The edit behind cbm_yaml_upsert_mapping_entry.
fn upsert_entry(path: &str, section: &str, key: &str, block: &str) -> c_int {
    status(locked(&c(path), false, |path| {
        mapping::edit_entry(
            path,
            section.as_bytes(),
            key.as_bytes(),
            Some(block.as_bytes()),
            false,
            false,
        )
    }))
}

fn remove_entry(path: &str, section: &str, key: &str) -> c_int {
    status(remove_mapping_entry(
        &c(path),
        section.as_bytes(),
        key.as_bytes(),
    ))
}

fn upsert_owned(path: &str, section: &str, key: &str, block: &str) -> c_int {
    owned(upsert_owned_mapping_entry(&c(path), section, key, block))
}

fn remove_owned(path: &str, section: &str, key: &str, block: &str) -> c_int {
    owned(remove_owned_mapping_entry(&c(path), section, key, block))
}

// The edits behind cbm_yaml_upsert_string_list_item and its remove twin.
fn list_item(path: &str, key: &str, item: &str, remove: bool) -> c_int {
    status(locked(&c(path), remove, |path| {
        string_list::edit_item(path, key.as_bytes(), item.as_bytes(), remove)
    }))
}

fn upsert_item(path: &str, key: &str, item: &str) -> c_int {
    list_item(path, key, item, false)
}

fn remove_item(path: &str, key: &str, item: &str) -> c_int {
    list_item(path, key, item, true)
}

const HOOK_PATH: [&[u8]; 2] = [b"hooks", b"pre_llm_call"];
const HOOK_IDENTITY: &str = "\"codebase-memory-mcp\"";
const HOOK_ITEM: &str = "- id: \"codebase-memory-mcp\"\n  type: \"command\"\n  \
                         command: \"/opt/Codebase Memory/bin/cbm\"\n";

fn sequence_item(
    path: &str,
    scalar: &str,
    canonical: &str,
    remove: bool,
) -> c_int {
    status(mapping_sequence_item(
        &c(path),
        &HOOK_PATH,
        b"id",
        scalar.as_bytes(),
        canonical.as_bytes(),
        remove,
    ))
}

fn upsert_hook(path: &str) -> c_int {
    sequence_item(path, HOOK_IDENTITY, HOOK_ITEM, false)
}

fn remove_hook(path: &str) -> c_int {
    sequence_item(path, HOOK_IDENTITY, HOOK_ITEM, true)
}

const HERMES_BLOCK: &str = "    command: \"/opt/codebase-memory-mcp\"\n";

fn hermes_upsert(fixture: &Fixture) -> c_int {
    upsert_owned(
        &fixture.path,
        "mcp_servers",
        "codebase-memory-mcp",
        HERMES_BLOCK,
    )
}

// The two real Hermes edits: the owned mapping entry and this sequence item.
fn hermes_hook_upsert(fixture: &Fixture) -> c_int {
    sequence_item(
        &fixture.path,
        "\"cbm-context\"",
        "- id: \"cbm-context\"\n  type: \"command\"\n  \
         command: \"/opt/codebase-memory-mcp\"\n",
        false,
    )
}

const BLOCK: &str = "    command: codebase-memory-mcp\n";

fn upsert_failed_unchanged(original: &str) {
    let fixture = Fixture::new(Some(original));
    assert_ne!(
        upsert_entry(&fixture.path, "mcp_servers", "codebase-memory", BLOCK),
        OK,
        "{original:?}"
    );
    assert_eq!(fixture.read(), original);
}

// At `phase`, write `content` over the target, first moving the original to
// `backup` when the identity must change too. The flag reports that it ran.
fn change_at(
    phase: Phase,
    content: &'static str,
    backup: Option<String>,
) -> Rc<Cell<bool>> {
    let ran = Rc::new(Cell::new(false));
    let seen = ran.clone();
    hook(phase, move |path: &Path| {
        if let Some(backup) = backup {
            fs::rename(path, backup).unwrap();
        }
        fs::write(path, content).unwrap();
        seen.set(true);
    });
    ran
}

#[cfg(unix)]
fn mode(path: &str) -> u32 {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

#[cfg(unix)]
fn is_symlink(path: &str) -> bool {
    fs::symlink_metadata(path).unwrap().file_type().is_symlink()
}

fn lock_released_state_is_safe(path: &str) -> bool {
    #[cfg(windows)]
    {
        !Path::new(path).exists()
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(state) = fs::symlink_metadata(path) else {
            return false;
        };
        state.file_type().is_file()
            && state.nlink() == 1
            // SAFETY: geteuid has no preconditions.
            && state.uid() == unsafe { libc::geteuid() }
            && state.mode() & 0o7777 == 0o600
    }
}

// C: config_yaml_edit_serializes_two_editor_instances
#[test]
fn serializes_two_editor_instances() {
    let fixture = Fixture::new(Some("model: fast\n"));
    let observed = Rc::new(Cell::new((false, OK)));
    let seen = observed.clone();
    hook(Phase::Precommit, move |path: &Path| {
        let path = path.to_str().unwrap();
        let lock = fs::metadata(format!("{path}.cbm-yaml.lock"));
        let expected_type = lock.is_ok_and(|state| {
            if cfg!(windows) {
                state.is_dir()
            } else {
                state.is_file()
            }
        });
        seen.set((expected_type, upsert_item(path, "read", "COMPETING.md")));
    });

    assert_eq!(upsert_item(&fixture.path, "read", "AGENTS.md"), OK);

    assert_eq!(observed.get(), (true, ERROR));
    let after = fixture.read();
    assert!(after.contains("  - \"AGENTS.md\"\n"));
    assert!(!after.contains("COMPETING.md"));
    assert!(lock_released_state_is_safe(&fixture.lock()));
    assert_eq!(fixture.temp_files(), 0);
}

// C: config_yaml_edit_missing_target_appearance_fails_without_replace
#[test]
fn missing_target_appearance_fails_without_replace() {
    let concurrent = "model: concurrently-created\n";
    let fixture = Fixture::new(None);
    let ran = change_at(Phase::Precommit, concurrent, None);

    assert_eq!(upsert_item(&fixture.path, "read", "AGENTS.md"), ERROR);

    assert!(ran.get());
    assert_eq!(fixture.read(), concurrent);
    assert!(lock_released_state_is_safe(&fixture.lock()));
    assert_eq!(fixture.temp_files(), 0);
}

// C: config_yaml_edit_rejects_stale_content_and_cleans_temp
#[test]
fn rejects_stale_content_and_cleans_temp() {
    let concurrent = "model: concurrent\n";
    let fixture = Fixture::new(Some("model: fast\n"));
    let ran = change_at(Phase::Precommit, concurrent, None);

    assert_eq!(
        upsert_entry(&fixture.path, "mcp_servers", "codebase-memory", BLOCK),
        ERROR
    );

    assert!(ran.get());
    assert_eq!(fixture.read(), concurrent);
    assert_eq!(fixture.temp_files(), 0);
}

// C: config_yaml_edit_rejects_stale_identity_with_same_content
#[test]
fn rejects_stale_identity_with_same_content() {
    let original = "model: fast\n";
    let fixture = Fixture::new(Some(original));
    let backup = fixture.sibling("original.yaml");
    let ran = change_at(Phase::Precommit, original, Some(backup.clone()));

    assert_eq!(
        upsert_entry(&fixture.path, "mcp_servers", "codebase-memory", BLOCK),
        ERROR
    );

    assert!(ran.get());
    assert_eq!(fixture.read(), original);
    assert_eq!(fixture.temp_files(), 0);
    fs::remove_file(backup).unwrap();
}

// C: config_yaml_edit_existing_target_swap_after_check_preserves_winner
#[test]
fn existing_target_swap_after_check_preserves_winner() {
    let winner = "model: winner\n";
    let fixture = Fixture::new(Some("model: fast\n"));
    let backup = fixture.sibling("original.yaml");
    let ran = change_at(Phase::Prepublish, winner, Some(backup.clone()));

    assert_eq!(
        upsert_entry(&fixture.path, "mcp_servers", "codebase-memory", BLOCK),
        ERROR
    );

    assert!(ran.get());
    assert_eq!(fixture.read(), winner);
    assert_eq!(fixture.temp_files(), 0);
    fs::remove_file(backup).unwrap();
    assert!(lock_released_state_is_safe(&fixture.lock()));
}

// C: config_yaml_edit_lock_postcreate_verification_failure_preserves_unsafe_sidecar
#[cfg(unix)]
#[test]
fn lock_postcreate_verification_failure_preserves_unsafe_sidecar() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let fixture = Fixture::new(Some("model: fast\n"));
    let ran = Rc::new(Cell::new(false));
    let seen = ran.clone();
    hook(Phase::LockPostcreate, move |lock: &Path| {
        fs::set_permissions(lock, fs::Permissions::from_mode(0o755)).unwrap();
        seen.set(true);
    });

    assert_eq!(upsert_item(&fixture.path, "read", "AGENTS.md"), ERROR);

    assert!(ran.get());
    let state = fs::symlink_metadata(fixture.lock()).unwrap();
    assert!(state.file_type().is_file());
    // SAFETY: geteuid has no preconditions.
    assert_eq!(state.uid(), unsafe { libc::geteuid() });
    assert_eq!(state.mode() & 0o777, 0o755);
    assert_eq!(fixture.temp_files(), 0);
}

// C: config_yaml_edit_reuses_persistent_safe_lock_sidecar
#[cfg(unix)]
#[test]
fn reuses_persistent_safe_lock_sidecar() {
    use std::os::unix::fs::MetadataExt;
    let fixture = Fixture::new(Some("model: fast\n"));

    assert_eq!(upsert_item(&fixture.path, "read", "AGENTS.md"), OK);
    assert!(lock_released_state_is_safe(&fixture.lock()));
    let first = fs::symlink_metadata(fixture.lock()).unwrap();

    assert_eq!(upsert_item(&fixture.path, "read", "CONVENTIONS.md"), OK);
    assert!(lock_released_state_is_safe(&fixture.lock()));
    let second = fs::symlink_metadata(fixture.lock()).unwrap();
    assert_eq!((first.dev(), first.ino()), (second.dev(), second.ino()));
    let after = fixture.read();
    assert!(after.contains("AGENTS.md"));
    assert!(after.contains("CONVENTIONS.md"));
}

// C: config_yaml_edit_rejects_symlink_lock_sidecar
#[cfg(unix)]
#[test]
fn rejects_symlink_lock_sidecar() {
    let original = "model: fast\n";
    let fixture = Fixture::new(Some(original));
    let target = fixture.sibling("foreign-lock");
    fs::write(&target, "foreign\n").unwrap();
    std::os::unix::fs::symlink(&target, fixture.lock()).unwrap();

    assert_eq!(upsert_item(&fixture.path, "read", "AGENTS.md"), ERROR);
    assert!(is_symlink(&fixture.lock()));
    assert_eq!(fixture.read(), original);
    assert_eq!(read(&target), "foreign\n");
}

// C: config_yaml_edit_rejects_hard_linked_lock_sidecar
#[cfg(unix)]
#[test]
fn rejects_hard_linked_lock_sidecar() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let original = "model: fast\n";
    let fixture = Fixture::new(Some(original));
    let source = fixture.sibling("foreign-lock");
    fs::write(&source, "foreign\n").unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();
    fs::hard_link(&source, fixture.lock()).unwrap();

    assert_eq!(upsert_item(&fixture.path, "read", "AGENTS.md"), ERROR);
    let source_state = fs::symlink_metadata(&source).unwrap();
    let lock_state = fs::symlink_metadata(fixture.lock()).unwrap();
    assert_eq!(source_state.ino(), lock_state.ino());
    assert_eq!(source_state.nlink(), 2);
    assert_eq!(fixture.read(), original);
}

// C: config_yaml_edit_rejects_unsafe_mode_lock_sidecar
#[cfg(unix)]
#[test]
fn rejects_unsafe_mode_lock_sidecar() {
    use std::os::unix::fs::PermissionsExt;
    let original = "model: fast\n";
    let fixture = Fixture::new(Some(original));
    fs::write(fixture.lock(), "foreign\n").unwrap();
    fs::set_permissions(fixture.lock(), fs::Permissions::from_mode(0o644))
        .unwrap();

    assert_eq!(upsert_item(&fixture.path, "read", "AGENTS.md"), ERROR);
    assert!(
        fs::symlink_metadata(fixture.lock())
            .unwrap()
            .file_type()
            .is_file()
    );
    assert_eq!(mode(&fixture.lock()) & 0o777, 0o644);
    assert_eq!(fixture.read(), original);
}

// C: config_yaml_edit_rejects_non_regular_path
#[test]
fn rejects_non_regular_path() {
    let fixture = Fixture::new(None);
    fs::create_dir_all(&fixture.path).unwrap();
    assert_eq!(upsert_item(&fixture.path, "read", "AGENTS.md"), ERROR);
    assert_eq!(fixture.temp_files(), 0);
}

#[cfg(unix)]
mod links {
    use super::*;
    use crate::clients::{
        config_edit_path_follow_add_root, config_edit_path_follow_clear,
        set_invoking_uid_for_test,
    };
    use std::os::unix::fs::symlink;

    // Observe links as another user, so a link this test owns is foreign.
    fn as_foreign_owner<T>(fixture: &Fixture, edit: impl FnOnce() -> T) -> T {
        config_edit_path_follow_add_root(&fixture.dir).unwrap();
        // SAFETY: geteuid has no preconditions.
        set_invoking_uid_for_test(Some(unsafe { libc::geteuid() } + 1));
        let result = edit();
        set_invoking_uid_for_test(None);
        config_edit_path_follow_clear();
        result
    }

    // C: config_yaml_edit_rejects_symlinks_without_touching_target
    #[test]
    fn rejects_symlinks_without_touching_target() {
        let original = "model: safe\n";
        let fixture = Fixture::new(None);
        let target = fixture.sibling("target.yaml");
        fs::write(&target, original).unwrap();
        symlink(&target, &fixture.path).unwrap();

        let foreign = as_foreign_owner(&fixture, || {
            upsert_item(&fixture.path, "read", "AGENTS.md")
        });
        assert_eq!(foreign, ERROR);
        assert!(is_symlink(&fixture.path));
        assert_eq!(read(&target), original);
        assert_eq!(fixture.temp_files(), 0);
    }

    // C: config_yaml_edit_follows_user_owned_symlink_in_place
    #[test]
    fn follows_user_owned_symlink_in_place() {
        let original = "model: safe\n";
        let fixture = Fixture::new(None);
        let target = fixture.sibling("target.yaml");
        let control = fixture.sibling("control.yaml");
        fs::write(&target, original).unwrap();
        fs::write(&control, original).unwrap();
        symlink("target.yaml", &fixture.path).unwrap();
        config_edit_path_follow_add_root(&fixture.dir).unwrap();

        assert_eq!(upsert_item(&fixture.path, "read", "AGENTS.md"), OK);
        assert_eq!(upsert_item(&control, "read", "AGENTS.md"), OK);
        assert!(is_symlink(&fixture.path));
        let through = read(&target);
        assert_eq!(through, read(&control));
        assert!(through.contains("AGENTS.md"));

        assert_eq!(remove_item(&fixture.path, "read", "AGENTS.md"), OK);
        assert_eq!(remove_item(&control, "read", "AGENTS.md"), OK);
        config_edit_path_follow_clear();
        assert!(is_symlink(&fixture.path));
        let through = read(&target);
        assert_eq!(through, read(&control));
        assert!(!through.contains("AGENTS.md"));
        assert_eq!(fixture.temp_files(), 0);
    }

    // C: config_yaml_edit_rejects_dangling_symlink
    #[test]
    fn rejects_dangling_symlink() {
        let fixture = Fixture::new(None);
        symlink(fixture.sibling("missing.yaml"), &fixture.path).unwrap();

        assert_eq!(upsert_item(&fixture.path, "read", "AGENTS.md"), ERROR);
        assert!(is_symlink(&fixture.path));
        assert_eq!(fixture.temp_files(), 0);
    }

    // C: config_yaml_edit_nested_sequence_rejects_symlink_byte_identically
    #[test]
    fn nested_sequence_rejects_symlink_byte_identically() {
        let original = "hooks:\n  pre_llm_call:\n    - id: \"other\"\n";
        let fixture = Fixture::new(None);
        let target = fixture.sibling("target-hooks.yaml");
        fs::write(&target, original).unwrap();
        symlink(&target, &fixture.path).unwrap();

        let foreign = as_foreign_owner(&fixture, || upsert_hook(&fixture.path));
        assert_eq!(foreign, ERROR);
        assert_eq!(read(&target), original);
        assert!(is_symlink(&fixture.path));
    }
}

#[cfg(unix)]
fn ownership(path: &str) -> (u32, u32, u32) {
    use std::os::unix::fs::MetadataExt;
    let state = fs::metadata(path).unwrap();
    (state.uid(), state.gid(), state.mode() & 0o7777)
}

#[cfg(unix)]
fn chmod(path: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

// C: config_yaml_edit_preserves_owner_group_and_mode
#[cfg(unix)]
#[test]
fn preserves_owner_group_and_mode() {
    let fixture = Fixture::new(Some("model: fast\n"));
    chmod(&fixture.path, 0o640);
    let before = ownership(&fixture.path);

    assert_eq!(upsert_item(&fixture.path, "read", "AGENTS.md"), OK);
    assert_eq!(ownership(&fixture.path), before);
}

// C: config_yaml_edit_rejects_hard_links_without_splitting_identity
#[cfg(unix)]
#[test]
fn rejects_hard_links_without_splitting_identity() {
    let original = "model: safe\n";
    let fixture = Fixture::new(Some(original));
    let alias = fixture.sibling("alias.yaml");
    fs::hard_link(&fixture.path, &alias).unwrap();

    assert_eq!(upsert_item(&fixture.path, "read", "AGENTS.md"), ERROR);
    assert_eq!(read(&alias), original);
    assert_eq!(fixture.temp_files(), 0);
}

// C: config_yaml_edit_encodes_dynamic_scalars_safely
#[test]
fn encodes_dynamic_scalars_safely() {
    assert_eq!(
        encode_double_quoted_scalar(
            "C:\\Users\\Zo\u{eb}\\\u{4ee3}\u{7801} #1: \"tool\"".as_bytes()
        )
        .unwrap(),
        "\"C:\\\\Users\\\\Zo\u{eb}\\\\\u{4ee3}\u{7801} #1: \\\"tool\\\"\""
            .as_bytes()
    );
    assert!(encode_double_quoted_scalar(b"line one\nline two").is_err());
    assert!(encode_double_quoted_scalar(b"bad\x01control").is_err());
}

// C: config_yaml_edit_rejects_newline_list_items
#[test]
fn rejects_newline_list_items() {
    let fixture = Fixture::new(Some("model: fast\n"));
    assert_eq!(upsert_item(&fixture.path, "read", "one\ntwo"), ERROR);
    assert_eq!(upsert_item(&fixture.path, "read", "one\rtwo"), ERROR);
    assert_eq!(fixture.read(), "model: fast\n");
}

// C: config_yaml_edit_absent_target_requires_safe_root_mapping
#[test]
fn absent_target_requires_safe_root_mapping() {
    for case in [
        "- sequence-root\n",
        "plain scalar root\n",
        "{}\n",
        "[]\n",
        "<<: *defaults\n",
        "? mcp_servers\n: {}\n",
        "\"bad\\xFF\": value\n",
        "%YAML 1.2\n---\nmodel: fast\n",
        "model: fast\n---\nother: value\n",
        "model: fast\n...\n",
    ] {
        upsert_failed_unchanged(case);
    }

    let safe = Fixture::new(Some("model:\n  fallbacks:\n    - local\n"));
    assert_eq!(
        upsert_entry(&safe.path, "mcp_servers", "codebase-memory", BLOCK),
        OK
    );
    let after = safe.read();
    assert!(after.contains("model:\n  fallbacks:\n    - local\n"));
    assert!(after.contains("mcp_servers:\n  codebase-memory:\n"));
}

// C: config_yaml_edit_rejects_semantic_target_key_aliases
#[test]
fn rejects_semantic_target_key_aliases() {
    for case in [
        "\"mcp\\x5fservers\":\n  other:\n    command: other\n",
        "mcp_servers:\n  \"codebase\\x2dmemory\":\n    command: other\n",
    ] {
        let fixture = Fixture::new(Some(case));
        assert_eq!(
            upsert_entry(&fixture.path, "mcp_servers", "codebase-memory", BLOCK),
            ERROR
        );
        assert_eq!(fixture.read(), case);
    }

    let case = "\"r\\x65ad\":\n  - docs.md\n";
    let list = Fixture::new(Some(case));
    assert_eq!(upsert_item(&list.path, "read", "AGENTS.md"), ERROR);
    assert_eq!(list.read(), case);
}

// C: config_yaml_edit_preserves_crlf_and_handles_no_final_newline
#[test]
fn preserves_crlf_and_handles_no_final_newline() {
    let crlf = Fixture::new(Some("model: fast\r\n"));
    assert_eq!(
        upsert_entry(&crlf.path, "mcp_servers", "codebase-memory", BLOCK),
        OK
    );
    assert_eq!(
        crlf.read(),
        "model: fast\r\nmcp_servers:\r\n  codebase-memory:\r\n    \
         command: codebase-memory-mcp\r\n"
    );

    let no_final_newline = Fixture::new(Some("model: fast"));
    assert_eq!(
        upsert_entry(
            &no_final_newline.path,
            "mcp_servers",
            "codebase-memory",
            BLOCK
        ),
        OK
    );
    assert_eq!(
        no_final_newline.read(),
        "model: fast\nmcp_servers:\n  codebase-memory:\n    \
         command: codebase-memory-mcp\n"
    );
}

// C: config_yaml_edit_hermes_mapping_lifecycle
#[test]
fn hermes_mapping_lifecycle() {
    let initial = "# Hermes settings\nmodel: fast\nmcp_servers:\n  \
                   # preserve sibling\n  other:\n    command: other-mcp\n\
                   theme: dark\n";
    let first_block =
        "    command: codebase-memory-mcp\n    args: [\"--stdio\"]\n";
    let replacement_block =
        "    command: /opt/codebase-memory-mcp\n    args: [\"--stdio\"]\n";
    let fixture = Fixture::new(Some(initial));
    let upsert = |block| {
        upsert_entry(&fixture.path, "mcp_servers", "codebase-memory", block)
    };

    assert_eq!(upsert(first_block), OK);
    let installed = fixture.read();
    assert!(installed.contains("# Hermes settings\n"));
    assert!(installed.contains("  # preserve sibling\n"));
    assert!(installed.contains("  other:\n    command: other-mcp\n"));
    assert!(installed.contains(
        "  codebase-memory:\n    command: codebase-memory-mcp\n    \
         args: [\"--stdio\"]\n"
    ));
    assert!(installed.contains("theme: dark\n"));
    assert_eq!(installed.matches("  codebase-memory:\n").count(), 1);

    assert_eq!(upsert(first_block), OK);
    assert_eq!(fixture.read(), installed);

    assert_eq!(upsert(replacement_block), OK);
    let replaced = fixture.read();
    assert!(replaced.contains("    command: /opt/codebase-memory-mcp\n"));
    assert!(!replaced.contains("    command: codebase-memory-mcp\n"));
    assert!(replaced.contains("  other:\n    command: other-mcp\n"));

    assert_eq!(
        remove_entry(&fixture.path, "mcp_servers", "codebase-memory"),
        OK
    );
    assert_eq!(fixture.read(), initial);
}

// C: config_yaml_edit_hermes_creates_missing_section
#[test]
fn hermes_creates_missing_section() {
    let block = "    command: codebase-memory-mcp\n    args: [\"--stdio\"]\n";
    let fixture = Fixture::new(None);
    let upsert =
        || upsert_entry(&fixture.path, "mcp_servers", "codebase-memory", block);

    assert_eq!(upsert(), OK);
    let installed = fixture.read();
    assert_eq!(
        installed,
        "mcp_servers:\n  codebase-memory:\n    \
         command: codebase-memory-mcp\n    args: [\"--stdio\"]\n"
    );

    assert_eq!(
        remove_entry(&fixture.path, "mcp_servers", "codebase-memory"),
        OK
    );
    assert_eq!(fixture.read(), "mcp_servers: {}\n");

    assert_eq!(upsert(), OK);
    assert_eq!(fixture.read(), installed);
}

// C: config_yaml_edit_goose_extensions_preserve_siblings
#[test]
fn goose_extensions_preserve_siblings() {
    let initial = "extensions:\n  shell:\n    type: builtin\n  telemetry:\n    \
                   enabled: false\nui: compact\n";
    let block = "    type: stdio\n    cmd: codebase-memory-mcp\n    args: []\n";
    let fixture = Fixture::new(Some(initial));

    assert_eq!(
        upsert_entry(&fixture.path, "extensions", "codebase-memory", block),
        OK
    );
    let installed = fixture.read();
    assert!(installed.contains("  shell:\n    type: builtin\n"));
    assert!(installed.contains("  telemetry:\n    enabled: false\n"));
    assert!(installed.contains(
        "  codebase-memory:\n    type: stdio\n    \
         cmd: codebase-memory-mcp\n    args: []\n"
    ));
    assert!(installed.contains("ui: compact\n"));

    assert_eq!(
        remove_entry(&fixture.path, "extensions", "codebase-memory"),
        OK
    );
    assert_eq!(fixture.read(), initial);
}

const GOOSE_BLOCK: &str = "    type: stdio\n    \
                           cmd: \"/opt/codebase-memory-mcp\"\n    args: []\n    \
                           enabled: true\n";

fn goose_upsert(fixture: &Fixture) -> c_int {
    upsert_owned(
        &fixture.path,
        "extensions",
        "codebase-memory-mcp",
        GOOSE_BLOCK,
    )
}

// C: config_yaml_edit_goose_accepts_empty_flow_mapping_in_sibling_issue1673
#[test]
fn goose_accepts_empty_flow_mapping_in_sibling_issue1673() {
    let demo = "extensions:\n  demo:\n    enabled: true\n    type: stdio\n    \
                cmd: /bin/true\n    args:\n    - --serve\n    envs: {}\n    \
                env_keys: []\n    timeout: 300\n";
    let tail = "GOOSE_THINKING_EFFORT: max\n";
    let fixture = Fixture::new(Some(&format!("{demo}{tail}")));

    assert_eq!(goose_upsert(&fixture), OK);
    assert_eq!(
        fixture.read(),
        format!("{demo}  codebase-memory-mcp:\n{GOOSE_BLOCK}{tail}")
    );
}

// C: config_yaml_edit_goose_still_rejects_nonempty_flow_mapping_issue1673
#[test]
fn goose_still_rejects_nonempty_flow_mapping_issue1673() {
    let initial = "extensions:\n  demo:\n    enabled: true\n    type: stdio\n    \
                   cmd: /bin/true\n    args: []\n    envs: {FOO: bar}\n    \
                   env_keys: []\n    timeout: 300\n";
    let fixture = Fixture::new(Some(initial));

    assert_eq!(goose_upsert(&fixture), ERROR);
    assert_eq!(fixture.read(), initial);
}

// C: config_yaml_edit_goose_still_rejects_merge_key_with_empty_mapping_issue1673
#[test]
fn goose_still_rejects_merge_key_with_empty_mapping_issue1673() {
    let initial = "extensions:\n  demo:\n    type: stdio\n    \
                   cmd: /bin/true\n    <<: {}\n";
    let fixture = Fixture::new(Some(initial));

    assert_eq!(goose_upsert(&fixture), ERROR);
    assert_eq!(fixture.read(), initial);
}

// Both Hermes edits accept `initial`. Returns the edited file.
fn hermes_accepts(initial: &str) -> String {
    let fixture = Fixture::new(Some(initial));
    assert_eq!(hermes_upsert(&fixture), OK);
    assert_eq!(hermes_hook_upsert(&fixture), OK);
    fixture.read()
}

// C: config_yaml_edit_hermes_accepts_empty_flow_sequence_value_issue1631
#[test]
fn hermes_accepts_empty_flow_sequence_value_issue1631() {
    let after = hermes_accepts("name: test\nplugins: []\n");
    assert!(after.contains("plugins: []\n"));
    assert!(after.contains("command: \"/opt/codebase-memory-mcp\"\n"));
}

// C: config_yaml_edit_hermes_accepts_empty_flow_mapping_value_issue1631
#[test]
fn hermes_accepts_empty_flow_mapping_value_issue1631() {
    let after = hermes_accepts("name: test\ntool_choice: {}\n");
    assert!(after.contains("tool_choice: {}\n"));
    assert!(after.contains("command: \"/opt/codebase-memory-mcp\"\n"));
}

// C: config_yaml_edit_hermes_accepts_column_zero_block_sequence_issue1631
#[test]
fn hermes_accepts_column_zero_block_sequence_issue1631() {
    let fixture = Fixture::new(Some("agents:\n- alpha\n- beta\nmodel: gpt\n"));
    assert_eq!(hermes_upsert(&fixture), OK);
    let after = fixture.read();
    assert!(after.contains("agents:\n- alpha\n- beta\n"));
    assert!(after.contains("command: \"/opt/codebase-memory-mcp\"\n"));
}

// C: config_yaml_edit_hermes_accepts_escaped_newline_in_double_quote_issue1631
#[test]
fn hermes_accepts_escaped_newline_in_double_quote_issue1631() {
    let after =
        hermes_accepts("name: test\npersona: \"line one \\\n  line two\"\n");
    assert!(after.contains("persona: \"line one \\\n"));
    assert!(after.contains("command: \"/opt/codebase-memory-mcp\"\n"));
}

// C: config_yaml_edit_hermes_hook_accepts_column_zero_sequence_issue1631
#[test]
fn hermes_hook_accepts_column_zero_sequence_issue1631() {
    let fixture = Fixture::new(Some("agents:\n- alpha\nmodel: gpt\n"));
    assert_eq!(hermes_hook_upsert(&fixture), OK);
    let after = fixture.read();
    assert!(after.contains("agents:\n- alpha\n"));
    assert!(after.contains("cbm-context"));
}

// C: config_yaml_edit_hermes_accepts_interior_apostrophe_and_plain_wrap_issue1631
#[test]
fn hermes_accepts_interior_apostrophe_and_plain_wrap_issue1631() {
    let after = hermes_accepts(
        "agent:\n  personalities:\n    \
         hype: YOOO LET'S GOOOO!!! I am SO PUMPED! Every question\n      \
         is AMAZING and we're gonna CRUSH IT together!\n  verbose: false\n",
    );
    assert!(after.contains("LET'S GOOOO"));
    assert!(after.contains("cbm-context"));
}

// C: config_yaml_edit_accepts_utf8_bom_issue1656
#[test]
fn accepts_utf8_bom_issue1656() {
    let after = hermes_accepts("\u{feff}model:\n  default: test\n");
    assert!(after.starts_with("\u{feff}model:"));
    assert!(after.contains("  default: test\n"));
    assert!(after.contains("command: \"/opt/codebase-memory-mcp\"\n"));
    assert!(after.contains("cbm-context"));
}

// C: config_yaml_edit_bom_before_our_own_section_stays_single_issue1656
#[test]
fn bom_before_our_own_section_stays_single_issue1656() {
    let fixture = Fixture::new(Some(
        "\u{feff}mcp_servers:\n  codebase-memory-mcp:\n    \
         command: \"/opt/codebase-memory-mcp\"\n",
    ));
    assert_eq!(hermes_upsert(&fixture), OK);
    let after = fixture.read();
    assert_eq!(after.matches("mcp_servers:").count(), 1);
    assert!(after.starts_with('\u{feff}'));
}

// Both Hermes edits append, so `initial` stays an untouched prefix.
fn hermes_keeps_prefix(initial: &str) {
    let after = hermes_accepts(initial);
    assert!(after.starts_with(initial));
    assert!(after.contains("cbm-context"));
}

// C: config_yaml_edit_hermes_accepts_interior_gt_in_plain_scalar_issue1924
#[test]
fn hermes_accepts_interior_gt_in_plain_scalar_issue1924() {
    hermes_keeps_prefix(
        "agent:\n  personalities:\n    probe: kaomoji face >w< here\n",
    );
}

// C: config_yaml_edit_hermes_accepts_interior_pipe_in_plain_scalar_issue1924
#[test]
fn hermes_accepts_interior_pipe_in_plain_scalar_issue1924() {
    hermes_keeps_prefix(
        "agent:\n  personalities:\n    probe: pipe char | mid value\n",
    );
}

// C: config_yaml_edit_hermes_accepts_interior_brackets_in_plain_scalar_issue1924
#[test]
fn hermes_accepts_interior_brackets_in_plain_scalar_issue1924() {
    hermes_keeps_prefix(
        "agent:\n  personalities:\n    probe: see docs[1] and args[] here\n",
    );
}

fn hermes_hook_refuses(initial: &str) {
    let fixture = Fixture::new(Some(initial));
    assert_eq!(hermes_hook_upsert(&fixture), ERROR, "{initial:?}");
    assert_eq!(fixture.read(), initial);
}

// C: config_yaml_edit_hermes_hook_still_refuses_block_scalar_value_issue1924
#[test]
fn hermes_hook_still_refuses_block_scalar_value_issue1924() {
    for initial in [
        "hooks:\n  probe: >\n    folded face\n",
        "hooks:\n  probe: |\n    literal face\n",
        "hooks:\n  probe: >-\n    chomped face\n",
    ] {
        hermes_hook_refuses(initial);
    }
}

// C: config_yaml_edit_hermes_hook_still_refuses_nonempty_flow_sequence_value_issue1924
#[test]
fn hermes_hook_still_refuses_nonempty_flow_sequence_value_issue1924() {
    hermes_hook_refuses("hooks:\n  probe: [a, b]\n");
}

// C: config_yaml_edit_repairs_prior_unquoted_command_entry_issue1631
#[test]
fn repairs_prior_unquoted_command_entry_issue1631() {
    let fixture = Fixture::new(Some(
        "mcp_servers:\n  obsidian:\n    url: \"<VALUE>\"\n  \
         codebase-memory-mcp:\n    \
         command: C:/Users/Administrator/AppData/Local/Programs/\
         codebase-memory-mcp/codebase-memory-mcp.exe\n",
    ));
    assert_eq!(hermes_upsert(&fixture), OK);
    let after = fixture.read();
    assert!(after.contains("  obsidian:\n    url: \"<VALUE>\"\n"));
    assert!(after.contains("command: \"/opt/codebase-memory-mcp\"\n"));
    assert!(!after.contains("Administrator"));
}

// C: config_yaml_edit_repairs_prior_goose_block_without_name
#[test]
fn repairs_prior_goose_block_without_name() {
    let fixture = Fixture::new(Some(
        "extensions:\n  codebase-memory-mcp:\n    type: stdio\n    \
         cmd: \"/old/place/codebase-memory-mcp\"\n    args: []\n    \
         enabled: true\n",
    ));
    let block = format!("    name: codebase-memory-mcp\n{GOOSE_BLOCK}");
    assert_eq!(
        upsert_owned(&fixture.path, "extensions", "codebase-memory-mcp", &block),
        OK
    );
    let after = fixture.read();
    assert!(after.contains("name: codebase-memory-mcp\n"));
    assert!(after.contains("cmd: \"/opt/codebase-memory-mcp\"\n"));
    assert!(!after.contains("/old/place/"));
}

// C: config_yaml_edit_still_refuses_truly_foreign_entry_under_our_key
#[test]
fn still_refuses_truly_foreign_entry_under_our_key() {
    let initial = "mcp_servers:\n  codebase-memory-mcp:\n    \
                   command: /usr/bin/somebody-elses-tool\n";
    let fixture = Fixture::new(Some(initial));
    assert_eq!(hermes_upsert(&fixture), FOREIGN);
    assert_eq!(fixture.read(), initial);
}

// C: config_yaml_edit_owned_agent_mapping_installs_idempotently_and_removes_exact_state
#[test]
fn owned_agent_mapping_installs_idempotently_and_removes_exact_state() {
    for (section, canonical) in
        [("mcp_servers", HERMES_BLOCK), ("extensions", GOOSE_BLOCK)]
    {
        let installed =
            format!("{section}:\n  codebase-memory-mcp:\n{canonical}");
        let fixture = Fixture::new(None);
        for _ in 0..2 {
            assert_eq!(
                upsert_owned(
                    &fixture.path,
                    section,
                    "codebase-memory-mcp",
                    canonical
                ),
                OK
            );
            assert_eq!(fixture.read(), installed);
        }

        assert_eq!(
            remove_owned(
                &fixture.path,
                section,
                "codebase-memory-mcp",
                canonical
            ),
            OK
        );
        assert_eq!(fixture.read(), format!("{section}: {{}}\n"));
    }
}

// C: config_yaml_edit_owned_agent_mapping_preserves_foreign_same_name_state
#[test]
fn owned_agent_mapping_preserves_foreign_same_name_state() {
    for (section, canonical, foreign) in [
        (
            "mcp_servers",
            HERMES_BLOCK,
            "mcp_servers:\n  codebase-memory-mcp:\n    \
             command: \"/opt/user-owned-mcp\"\n",
        ),
        (
            "mcp_servers",
            HERMES_BLOCK,
            "mcp_servers:\n  codebase-memory-mcp:\n    \
             command: \"/opt/codebase-memory-mcp\"\n    \
             startup_timeout_sec: 45\n",
        ),
        (
            "extensions",
            GOOSE_BLOCK,
            "extensions:\n  codebase-memory-mcp:\n    type: stdio\n    \
             cmd: \"/opt/user-owned-mcp\"\n    args: [\"--custom\"]\n    \
             enabled: true\n",
        ),
        (
            "extensions",
            GOOSE_BLOCK,
            "extensions:\n  codebase-memory-mcp:\n    type: stdio\n    \
             cmd: \"/opt/codebase-memory-mcp\"\n    args: []\n    \
             enabled: true\n    startup_timeout_sec: 45\n",
        ),
    ] {
        let fixture = Fixture::new(Some(foreign));
        assert_eq!(
            upsert_owned(
                &fixture.path,
                section,
                "codebase-memory-mcp",
                canonical
            ),
            FOREIGN
        );
        assert_eq!(fixture.read(), foreign);

        assert_eq!(
            remove_owned(
                &fixture.path,
                section,
                "codebase-memory-mcp",
                canonical
            ),
            FOREIGN
        );
        assert_eq!(fixture.read(), foreign);
    }
}

// C: config_yaml_edit_mapping_remove_first_middle_last
#[test]
fn mapping_remove_first_middle_last() {
    let fixture = Fixture::new(Some(
        "extensions:\n  first:\n    type: one\n  middle:\n    type: two\n  \
         last:\n    type: three\nmode: keep\n",
    ));

    assert_eq!(remove_entry(&fixture.path, "extensions", "first"), OK);
    assert_eq!(
        fixture.read(),
        "extensions:\n  middle:\n    type: two\n  last:\n    type: three\n\
         mode: keep\n"
    );

    assert_eq!(remove_entry(&fixture.path, "extensions", "middle"), OK);
    assert_eq!(
        fixture.read(),
        "extensions:\n  last:\n    type: three\nmode: keep\n"
    );

    assert_eq!(remove_entry(&fixture.path, "extensions", "last"), OK);
    assert_eq!(fixture.read(), "extensions: {}\nmode: keep\n");
}

// C: config_yaml_edit_mapping_remove_last_preserves_section_comments
#[test]
fn mapping_remove_last_preserves_section_comments() {
    let fixture = Fixture::new(Some(
        "extensions: # preserve section comment\n  # preserve user note\n  \
         codebase-memory:\n    type: stdio\nmode: keep\n",
    ));

    assert_eq!(
        remove_entry(&fixture.path, "extensions", "codebase-memory"),
        OK
    );
    assert_eq!(
        fixture.read(),
        "extensions: {} # preserve section comment\n  # preserve user note\n\
         mode: keep\n"
    );
}

// C: config_yaml_edit_mapping_entry_is_explicit_managed_boundary
#[test]
fn mapping_entry_is_explicit_managed_boundary() {
    let fixture = Fixture::new(Some(
        "mcp_servers:\n  codebase-memory:\n    command: old-binary\n    \
         user_added_field: replaced-with-managed-entry\n  user-server:\n    \
         command: preserve-me\n",
    ));

    assert_eq!(
        upsert_entry(
            &fixture.path,
            "mcp_servers",
            "codebase-memory",
            "    command: new-binary\n    args: []\n"
        ),
        OK
    );
    let after = fixture.read();
    assert!(after.contains(
        "  codebase-memory:\n    command: new-binary\n    args: []\n"
    ));
    assert!(!after.contains("user_added_field"));
    assert!(after.contains("  user-server:\n    command: preserve-me\n"));
}

// C: config_yaml_edit_aider_absent_read_key
#[test]
fn aider_absent_read_key() {
    let fixture = Fixture::new(None);

    for _ in 0..2 {
        assert_eq!(upsert_item(&fixture.path, "read", "AGENTS.md"), OK);
        assert_eq!(fixture.read(), "read:\n  - \"AGENTS.md\"\n");
    }

    assert_eq!(remove_item(&fixture.path, "read", "AGENTS.md"), OK);
    assert_eq!(fixture.read(), "");
}

// C: config_yaml_edit_aider_scalar_read_add_remove
#[test]
fn aider_scalar_read_add_remove() {
    let fixture = Fixture::new(Some(
        "model: sonnet\nread: docs.md # keep read comment\ncolor: auto\n",
    ));

    assert_eq!(upsert_item(&fixture.path, "read", "AGENTS.md"), OK);
    assert_eq!(
        fixture.read(),
        "model: sonnet\nread: [docs.md, \"AGENTS.md\"] # keep read comment\n\
         color: auto\n"
    );

    assert_eq!(remove_item(&fixture.path, "read", "docs.md"), OK);
    assert_eq!(
        fixture.read(),
        "model: sonnet\nread: [\"AGENTS.md\"] # keep read comment\n\
         color: auto\n"
    );

    assert_eq!(remove_item(&fixture.path, "read", "AGENTS.md"), OK);
    assert_eq!(fixture.read(), "model: sonnet\ncolor: auto\n");
}

// C: config_yaml_edit_aider_flow_read_add_remove
#[test]
fn aider_flow_read_add_remove() {
    let fixture = Fixture::new(Some(
        "read: [README.md, 'notes file.md'] # user list\nmodel: local\n",
    ));

    assert_eq!(upsert_item(&fixture.path, "read", "docs:guide #1.md"), OK);
    assert_eq!(
        fixture.read(),
        "read: [README.md, 'notes file.md', \"docs:guide #1.md\"] \
         # user list\nmodel: local\n"
    );

    assert_eq!(remove_item(&fixture.path, "read", "notes file.md"), OK);
    assert_eq!(
        fixture.read(),
        "read: [README.md, \"docs:guide #1.md\"] # user list\nmodel: local\n"
    );
}

// C: config_yaml_edit_aider_block_read_add_remove
#[test]
fn aider_block_read_add_remove() {
    let fixture = Fixture::new(Some(
        "read:\n  - README.md\n  # preserve list comment\n  \
         - \"docs/file.md\"\nmodel: local\n",
    ));

    assert_eq!(upsert_item(&fixture.path, "read", "AGENTS.md"), OK);
    assert_eq!(
        fixture.read(),
        "read:\n  - README.md\n  # preserve list comment\n  \
         - \"docs/file.md\"\n  - \"AGENTS.md\"\nmodel: local\n"
    );

    assert_eq!(remove_item(&fixture.path, "read", "docs/file.md"), OK);
    assert_eq!(
        fixture.read(),
        "read:\n  - README.md\n  # preserve list comment\n  \
         - \"AGENTS.md\"\nmodel: local\n"
    );

    assert_eq!(remove_item(&fixture.path, "read", "AGENTS.md"), OK);
    assert_eq!(
        fixture.read(),
        "read:\n  - README.md\n  # preserve list comment\nmodel: local\n"
    );
}

// C: config_yaml_edit_quotes_windows_path_safely
#[test]
fn quotes_windows_path_safely() {
    let item = "C:\\Users\\Ada\\My \"Notes\": #1.md";
    let fixture = Fixture::new(None);

    for _ in 0..2 {
        assert_eq!(upsert_item(&fixture.path, "read", item), OK);
        assert_eq!(
            fixture.read(),
            "read:\n  - \"C:\\\\Users\\\\Ada\\\\My \\\"Notes\\\": #1.md\"\n"
        );
    }

    assert_eq!(remove_item(&fixture.path, "read", item), OK);
    assert_eq!(fixture.read(), "");
}

// C: config_yaml_edit_mapping_ambiguity_fails_unchanged
#[test]
fn mapping_ambiguity_fails_unchanged() {
    for case in [
        "mcp_servers:\n  one:\n    command: one\nmcp_servers:\n",
        "mcp_servers:\n  codebase-memory:\n    command: one\n  \
         codebase-memory:\n    command: two\n",
        "mcp_servers:\n   codebase-memory:\n    command: bad-indent\n",
        "mcp_servers:\n\tcodebase-memory:\n\t\tcommand: tabbed\n",
        "mcp_servers: &shared\n  other:\n    command: other\n",
        "mcp_servers:\n  <<: *defaults\n  other:\n    command: other\n",
        "mcp_servers: {codebase-memory: {command: codebase-memory-mcp}}\n",
        "mcp_servers:\n  other:\n    description: >\n      folded text\n",
    ] {
        let fixture = Fixture::new(Some(case));
        assert_eq!(
            upsert_entry(&fixture.path, "mcp_servers", "codebase-memory", BLOCK),
            ERROR,
            "{case:?}"
        );
        assert_eq!(fixture.read(), case);
    }

    let safe = "mcp_servers:\n  other:\n    command: other\n";
    for block in [
        "    command: &shared\n",
        "    command: /tmp/tool # truncated\n",
    ] {
        let fixture = Fixture::new(Some(safe));
        assert_eq!(
            upsert_entry(&fixture.path, "mcp_servers", "codebase-memory", block),
            ERROR
        );
        assert_eq!(fixture.read(), safe);
    }

    let quoted_hash = Fixture::new(Some(safe));
    assert_eq!(
        upsert_entry(
            &quoted_hash.path,
            "mcp_servers",
            "codebase-memory",
            "    command: \"/tmp/tool # literal\"\n"
        ),
        OK
    );
    assert!(
        quoted_hash
            .read()
            .contains("    command: \"/tmp/tool # literal\"\n")
    );
}

// C: config_yaml_edit_list_ambiguity_fails_unchanged
#[test]
fn list_ambiguity_fails_unchanged() {
    for case in [
        "read: one.md\nread: two.md\n",
        "read: *defaults\nmodel: local\n",
        "read: |\n  one.md\n",
        "read: {path: one.md}\n",
        "read:\n  - &shared one.md\n",
        "read:\n   - three-space-indent.md\n",
        "read:\n  - good.md\n  # bad\x01control\n",
    ] {
        let fixture = Fixture::new(Some(case));
        assert_eq!(
            upsert_item(&fixture.path, "read", "AGENTS.md"),
            ERROR,
            "{case:?}"
        );
        assert_eq!(fixture.read(), case);
    }
}

// C: config_yaml_edit_nested_sequence_preserves_siblings_comments_and_is_idempotent
#[test]
fn nested_sequence_preserves_siblings_comments_and_is_idempotent() {
    let fixture = Fixture::new(Some(
        "# user header\nhooks:\n  session_start:\n    \
         - id: \"session-owner\"\n      command: \"session-command\"\n  \
         pre_llm_call:\n    # preserve same-event comment\n    \
         - id: \"other-hook\"\n      command: \"other-command\"\n  \
         post_llm_call:\n    - id: \"post-owner\"\n      \
         command: \"post-command\"\nmodel: local\n",
    ));
    assert_eq!(upsert_hook(&fixture.path), OK);
    let installed = fixture.read();
    for kept in [
        "# user header\n",
        "    # preserve same-event comment\n",
        "    - id: \"other-hook\"\n",
        "  session_start:\n",
        "  post_llm_call:\n",
        "model: local\n",
        "    - id: \"codebase-memory-mcp\"\n      type: \"command\"\n      \
         command: \"/opt/Codebase Memory/bin/cbm\"\n",
    ] {
        assert!(installed.contains(kept), "{kept:?}");
    }
    assert_eq!(installed.matches("id: \"codebase-memory-mcp\"").count(), 1);

    assert_eq!(upsert_hook(&fixture.path), OK);
    assert_eq!(fixture.read(), installed);
}

// C: config_yaml_edit_nested_sequence_creates_missing_file_section_and_list
#[test]
fn nested_sequence_creates_missing_file_section_and_list() {
    for initial in [
        None,
        Some("model: local\n"),
        Some(
            "hooks:\n  session_start:\n    - id: \"keep\"\n      \
             command: \"keep\"\n",
        ),
    ] {
        let fixture = Fixture::new(initial);
        assert_eq!(upsert_hook(&fixture.path), OK);
        let installed = fixture.read();
        assert!(installed.contains("hooks:\n"));
        assert!(installed.contains("  pre_llm_call:\n"));
        assert!(installed.contains("    - id: \"codebase-memory-mcp\"\n"));
        assert_eq!(installed.matches("id: \"codebase-memory-mcp\"").count(), 1);
        let initial = initial.unwrap_or_default();
        if initial.contains("model:") {
            assert!(installed.contains("model: local\n"));
        }
        if initial.contains("session_start:") {
            assert!(installed.contains("  session_start:\n"));
            assert!(installed.contains("    - id: \"keep\"\n"));
        }
    }
}

// C: config_yaml_edit_nested_sequence_preserves_crlf
#[test]
fn nested_sequence_preserves_crlf() {
    let fixture = Fixture::new(Some(
        "hooks:\r\n  pre_llm_call:\r\n    - id: \"other\"\r\n      \
         command: \"other\"\r\n",
    ));
    #[cfg(unix)]
    chmod(&fixture.path, 0o640);
    #[cfg(unix)]
    let before = ownership(&fixture.path);

    assert_eq!(upsert_hook(&fixture.path), OK);
    let after = fixture.read();
    assert_eq!(after.matches('\n').count(), after.matches("\r\n").count());
    assert!(after.contains("    - id: \"codebase-memory-mcp\"\r\n"));
    #[cfg(unix)]
    assert_eq!(ownership(&fixture.path), before);
}

// C: config_yaml_edit_nested_sequence_foreign_identity_is_preserved
#[test]
fn nested_sequence_foreign_identity_is_preserved() {
    for case in [
        "hooks:\n  pre_llm_call:\n    - id: \"codebase-memory-mcp\"\n      \
         type: \"command\"\n      command: \"foreign\"\n",
        "hooks:\n  pre_llm_call:\n    - id: \"codebase-memory-mcp\"\n      \
         type: \"command\"\n      \
         command: \"/opt/Codebase Memory/bin/cbm\"\n      timeout: 30\n",
    ] {
        let fixture = Fixture::new(Some(case));
        assert_eq!(upsert_hook(&fixture.path), FOREIGN);
        assert_eq!(fixture.read(), case);
        assert_eq!(remove_hook(&fixture.path), FOREIGN);
        assert_eq!(fixture.read(), case);
    }
}

// C: config_yaml_edit_nested_sequence_removes_only_exact_canonical_item
#[test]
fn nested_sequence_removes_only_exact_canonical_item() {
    let fixture = Fixture::new(Some(
        "hooks:\n  pre_llm_call:\n    - id: \"other-hook\"\n      \
         command: \"other\"\n    - id: \"codebase-memory-mcp\"\n      \
         type: \"command\"\n      \
         command: \"/opt/Codebase Memory/bin/cbm\"\n  post_llm_call:\n    \
         - id: \"post\"\n      command: \"post\"\n",
    ));
    assert_eq!(remove_hook(&fixture.path), OK);
    let removed = fixture.read();
    assert!(!removed.contains("id: \"codebase-memory-mcp\""));
    assert!(removed.contains("    - id: \"other-hook\"\n"));
    assert!(removed.contains("  post_llm_call:\n"));
    assert_eq!(remove_hook(&fixture.path), OK);
    assert_eq!(fixture.read(), removed);
}

// C: config_yaml_edit_nested_sequence_reinserts_under_emptied_parent
#[test]
fn nested_sequence_reinserts_under_emptied_parent() {
    let fixture = Fixture::new(Some("theme: x\n"));
    assert_eq!(upsert_hook(&fixture.path), OK);
    let first = fixture.read();
    assert_eq!(remove_hook(&fixture.path), OK);
    assert_eq!(remove_entry(&fixture.path, "hooks", "pre_llm_call"), OK);
    assert_eq!(fixture.read(), "theme: x\nhooks: {}\n");
    assert_eq!(remove_hook(&fixture.path), OK);
    assert_eq!(upsert_hook(&fixture.path), OK);
    assert_eq!(fixture.read(), first);
}

// C: config_yaml_edit_nested_sequence_expands_explicit_empty_parent_mapping
#[test]
fn nested_sequence_expands_explicit_empty_parent_mapping() {
    let item_lf = "  pre_llm_call:\n    - id: \"codebase-memory-mcp\"\n      \
                   type: \"command\"\n      \
                   command: \"/opt/Codebase Memory/bin/cbm\"\n";
    let item_crlf = item_lf.replace('\n', "\r\n");
    for (initial, header, item, tail) in [
        (
            "theme: x\nhooks: {} # keep me\nafter: 1\n",
            "theme: x\nhooks: # keep me\n",
            item_lf,
            "after: 1\n",
        ),
        (
            "theme: x\r\nhooks: {}\r\nafter: 1\r\n",
            "theme: x\r\nhooks:\r\n",
            item_crlf.as_str(),
            "after: 1\r\n",
        ),
        ("theme: x\nhooks: {}", "theme: x\nhooks:\n", item_lf, ""),
        (
            "hooks: {}\n# trailing note\n",
            "hooks:\n# trailing note\n",
            item_lf,
            "",
        ),
    ] {
        let fixture = Fixture::new(Some(initial));
        assert_eq!(remove_hook(&fixture.path), OK);
        assert_eq!(fixture.read(), initial);
        for _ in 0..2 {
            assert_eq!(upsert_hook(&fixture.path), OK);
            assert_eq!(fixture.read(), format!("{header}{item}{tail}"));
        }
    }
}

// C: config_yaml_edit_nested_sequence_still_refuses_non_empty_parent_flow
#[test]
fn nested_sequence_still_refuses_non_empty_parent_flow() {
    for case in [
        "hooks:\n  pre_llm_call: {}\n",
        "hooks: {pre_llm_call: []}\n",
        "hooks: []\n",
        "hooks: {}\n  pre_llm_call:\n    - id: \"codebase-memory-mcp\"\n",
    ] {
        let fixture = Fixture::new(Some(case));
        assert_eq!(upsert_hook(&fixture.path), ERROR, "{case:?}");
        assert_eq!(remove_hook(&fixture.path), ERROR, "{case:?}");
        assert_eq!(fixture.read(), case);
    }
}

// C: config_yaml_edit_remove_on_absent_config_is_a_no_op
#[test]
fn remove_on_absent_config_is_a_no_op() {
    let fixture = Fixture::new(None);
    let absent = fixture.sibling("no-such-dir/config.yaml");

    assert_eq!(remove_hook(&absent), OK);
    assert_eq!(
        remove_owned(
            &absent,
            "mcp_servers",
            "codebase-memory-mcp",
            "    command: \"/opt/cbm\"\n"
        ),
        OK
    );
    assert_eq!(remove_entry(&absent, "hooks", "pre_llm_call"), OK);
    assert_eq!(remove_item(&absent, "read", "AGENTS.md"), OK);

    assert!(fs::symlink_metadata(&absent).is_err());
    assert!(fs::symlink_metadata(fixture.sibling("no-such-dir")).is_err());
}

// C: config_yaml_edit_nested_sequence_ignores_foreign_flow_and_block_scalars_issue2209
#[test]
fn nested_sequence_ignores_foreign_flow_and_block_scalars_issue2209() {
    let initial = "plugins:\n  enabled: [disk-cleanup]\nplatform_toolsets:\n  \
                   cli: [hermes-cli]\n  telegram: [hermes-telegram]\n\
                   toolsets: [all]\nagent:\n  system_prompt: |\n    \
                   You are helpful.\n      - keep: [this, text]\n  note: >\n    \
                   folded\nmodel:\n  \
                   default: \"anthropic/claude-opus-4.6\"\n";
    let fixture = Fixture::new(Some(initial));
    assert_eq!(upsert_hook(&fixture.path), OK);
    let installed = fixture.read();
    assert!(installed.starts_with(initial));
    assert!(installed.contains(
        "hooks:\n  pre_llm_call:\n    - id: \"codebase-memory-mcp\"\n"
    ));
    assert_eq!(upsert_hook(&fixture.path), OK);
    assert_eq!(fixture.read(), installed);

    assert_eq!(remove_hook(&fixture.path), OK);
    let removed = fixture.read();
    assert!(!removed.contains("codebase-memory-mcp"));
    assert!(removed.starts_with(initial));
}

// C: config_yaml_edit_nested_sequence_ambiguity_fails_byte_identically
#[test]
fn nested_sequence_ambiguity_fails_byte_identically() {
    for case in [
        "hooks:\n   pre_llm_call:\n    - id: \"bad-indent\"\n",
        "hooks:\n  pre_llm_call:\n    - id: \"one\"\nhooks:\n  keep: true\n",
        "hooks:\n  pre_llm_call:\n    - id: \"one\"\n  pre_llm_call:\n    \
         - id: \"two\"\n",
        "shared: &shared\n  - id: \"other\"\nhooks:\n  pre_llm_call: *shared\n",
        "hooks: {pre_llm_call: []}\n",
        "hooks:\n  pre_llm_call: [{id: \"other\", command: \"other\"}]\n",
        "hooks:\n  pre_llm_call:\n    - id: \"unterminated\n",
        "hooks:\n  pre_llm_call:\n    - id: \"codebase-memory-mcp\"\n      \
         command: \"one\"\n    - id: \"codebase-memory-mcp\"\n      \
         command: \"two\"\n",
    ] {
        let fixture = Fixture::new(Some(case));
        assert_eq!(upsert_hook(&fixture.path), ERROR, "{case:?}");
        assert_eq!(fixture.read(), case);
    }
}

// C: config_yaml_edit_accepts_interior_asterisk_in_plain_scalar_issue1631
#[test]
fn accepts_interior_asterisk_in_plain_scalar_issue1631() {
    let fixture = Fixture::new(Some("existing:\n  keep: 1\n"));
    assert_eq!(
        upsert_entry(
            &fixture.path,
            "hooks",
            "cbm",
            "    value: use *emphasis* and 2 * 3\n"
        ),
        OK
    );
    assert!(fixture.read().contains("value: use *emphasis* and 2 * 3"));
}

// C: config_yaml_edit_still_refuses_leading_alias_issue1631
#[test]
fn still_refuses_leading_alias_issue1631() {
    let original = "existing:\n  keep: 1\n";
    let fixture = Fixture::new(Some(original));
    assert_ne!(
        upsert_entry(&fixture.path, "hooks", "cbm", "    value: *alias\n"),
        OK
    );
    assert_eq!(fixture.read(), original);
}
