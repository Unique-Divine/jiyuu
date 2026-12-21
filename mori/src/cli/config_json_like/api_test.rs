//! The editor against real files in a scratch directory.

#[cfg(unix)]
use std::cell::Cell;
use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};

use super::super::file::hooks::{Phase, hook};
use super::*;

struct Fixture {
    dir: PathBuf,
    path: CString,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mori-json-like-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&dir).unwrap();
        let fixture = Self {
            path: c_path(&dir.join("config.json")),
            dir,
        };
        assert!(fixture.path.to_bytes().len() < 600);
        fixture
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn target(&self) -> PathBuf {
        self.file("config.json")
    }

    fn write(&self, content: &str) {
        fs::write(self.target(), content).unwrap();
    }

    fn read(&self) -> String {
        fs::read_to_string(self.target()).unwrap()
    }

    /// Staging files left in the directory, for any document.
    fn temps(&self) -> usize {
        fs::read_dir(&self.dir)
            .unwrap()
            .filter(|entry| {
                let name = entry.as_ref().unwrap().file_name();
                name.to_string_lossy().contains(".cbm.tmp.")
            })
            .count()
    }

    /// `original` survives a refused upsert byte for byte.
    fn refuses(&self, original: &str, path: &[&str], key: &str, raw: &str) {
        self.write(original);
        assert!(!upsert(&self.path, path, key, raw), "{original}");
        assert_eq!(self.read(), original);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn c_path(path: &Path) -> CString {
    CString::new(path.to_str().unwrap()).unwrap()
}

fn upsert(file: &CStr, path: &[&str], key: &str, raw: &str) -> bool {
    upsert_entry(file, path, key, raw.as_bytes()).is_ok()
}

// The unconditional removal the C tests reached through the C ABI.
fn remove(file: &CStr, path: &[&str], key: &str) -> bool {
    location(file, path, key)
        .and_then(|location| location.edit(Edit::Remove, Expected::Any))
        .is_ok()
}

fn add(file: &CStr, path: &[&str], key: &str, value: &str) -> bool {
    add_unique_string_at_path(file, path, key, value).is_ok()
}

fn remove_string(file: &CStr, path: &[&str], key: &str, value: &str) -> bool {
    remove_string_at_path(file, path, key, value).is_ok()
}

/// At `phase`, replace the file's content, first moving the old file to
/// `backup` when the race should also change the file identity.
fn race(phase: Phase, content: &'static str, backup: Option<PathBuf>) {
    hook(phase, move |path| {
        let path = Path::new(path.to_str().unwrap());
        if let Some(backup) = backup {
            fs::rename(path, backup).unwrap();
        }
        fs::write(path, content).unwrap();
    });
}

// C: config_json_like_rejects_stale_content_and_cleans_temp
#[test]
fn rejects_stale_content_and_cleans_temp() {
    let fixture = Fixture::new();
    fixture.write("{\"keep\":1}\n");
    race(Phase::Precommit, "{\"concurrent\":true}\n", None);

    assert!(!upsert(&fixture.path, &[], "owned", "true"));
    assert_eq!(fixture.read(), "{\"concurrent\":true}\n");
    assert_eq!(fixture.temps(), 0);
}

// C: config_json_like_rejects_stale_identity_with_same_content
#[test]
fn rejects_stale_identity_with_same_content() {
    let fixture = Fixture::new();
    let original = "{\"keep\":1}\n";
    fixture.write(original);
    race(
        Phase::Precommit,
        original,
        Some(fixture.file("original.json")),
    );

    assert!(!upsert(&fixture.path, &[], "owned", "true"));
    assert_eq!(fixture.read(), original);
    assert!(fixture.file("original.json").exists());
    assert_eq!(fixture.temps(), 0);
}

// C: config_json_like_missing_target_race_does_not_replace_winner
#[test]
fn missing_target_race_does_not_replace_winner() {
    let fixture = Fixture::new();
    race(Phase::Prepublish, "{\"winner\":true}\n", None);

    assert!(!upsert(&fixture.path, &[], "owned", "true"));
    assert_eq!(fixture.read(), "{\"winner\":true}\n");
    assert_eq!(fixture.temps(), 0);
}

// C: config_json_like_existing_target_swap_after_check_preserves_winner
#[test]
fn existing_target_swap_after_check_preserves_winner() {
    let fixture = Fixture::new();
    fixture.write("{\"keep\":1}\n");
    race(
        Phase::Prepublish,
        "{\"winner\":true}\n",
        Some(fixture.file("original.json")),
    );

    assert!(!upsert(&fixture.path, &[], "owned", "true"));
    assert_eq!(fixture.read(), "{\"winner\":true}\n");
    assert!(fixture.file("original.json").exists());
    assert_eq!(fixture.temps(), 0);
}

// C: config_json_like_rejects_non_regular_path
#[test]
fn rejects_non_regular_path() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.target()).unwrap();

    assert!(!upsert(&fixture.path, &[], "owned", "true"));
    assert_eq!(fixture.temps(), 0);
}

#[cfg(unix)]
mod links {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    use super::*;
    use crate::clients::{
        config_edit_path_follow_add_root, config_edit_path_follow_clear,
        config_edit_path_refusal, set_identity_skew_for_test,
        set_invoking_uid_for_test,
    };

    const TARGET: &str = "{\"target\":true}\n";

    /// Opts the fixture directory in, and resets every path seam on drop.
    struct Follow;

    impl Follow {
        fn root(root: &Path) -> Self {
            config_edit_path_follow_clear();
            config_edit_path_follow_add_root(root).unwrap();
            Self
        }
    }

    impl Drop for Follow {
        fn drop(&mut self) {
            set_invoking_uid_for_test(None);
            set_identity_skew_for_test(false);
            config_edit_path_follow_clear();
        }
    }

    fn euid() -> u32 {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() }
    }

    fn is_link(path: &Path) -> bool {
        path.symlink_metadata().unwrap().file_type().is_symlink()
    }

    fn lookup(file: &CStr) -> Result<Option<Vec<u8>>> {
        get_string_at_path(file, &["options"], "context_paths")
    }

    /// A fixture whose config.json links to target.json.
    fn linked() -> (Fixture, PathBuf) {
        let fixture = Fixture::new();
        let target = fixture.file("target.json");
        fs::write(&target, TARGET).unwrap();
        symlink(&target, fixture.target()).unwrap();
        (fixture, target)
    }

    /// The upsert is refused for `reason`; link and target stay untouched.
    fn refused(fixture: &Fixture, target: &Path, reason: &str) {
        assert!(!upsert(&fixture.path, &[], "owned", "true"));
        let refusal = config_edit_path_refusal(&fixture.target()).unwrap();
        assert!(refusal.contains(reason), "{refusal}");
        assert!(is_link(&fixture.target()));
        assert_eq!(fs::read_to_string(target).unwrap(), TARGET);
        assert_eq!(fixture.temps(), 0);
    }

    // A test cannot create a link owned by someone else without root, so the
    // seam moves the observer instead.
    // C: config_json_like_rejects_foreign_owned_symlink_without_touching_target
    #[test]
    fn rejects_foreign_owned_symlink_without_touching_target() {
        let (fixture, target) = linked();
        let _follow = Follow::root(&fixture.dir);
        set_invoking_uid_for_test(Some(euid() + 1));

        refused(&fixture, &target, "not the invoking user");
    }

    // A real root run hands the link to an unprivileged owner first.
    // C: config_json_like_root_refuses_user_owned_symlink
    #[test]
    fn root_refuses_user_owned_symlink() {
        let (fixture, target) = linked();
        if euid() == 0 {
            std::os::unix::fs::lchown(
                fixture.target(),
                Some(65534),
                Some(65534),
            )
            .unwrap();
        }
        let _follow = Follow::root(&fixture.dir);
        set_invoking_uid_for_test(Some(0));

        refused(&fixture, &target, "root process");
    }

    // C: config_json_like_refuses_dangling_symlink
    #[test]
    fn refuses_dangling_symlink() {
        let fixture = Fixture::new();
        let missing = fixture.file("missing.json");
        symlink(&missing, fixture.target()).unwrap();
        let _follow = Follow::root(&fixture.dir);

        assert!(!upsert(&fixture.path, &[], "owned", "true"));
        assert!(read_document(&fixture.path).is_err());
        let refusal = config_edit_path_refusal(&fixture.target()).unwrap();
        assert!(refusal.contains("dangling"), "{refusal}");
        assert!(is_link(&fixture.target()));
        assert!(missing.symlink_metadata().is_err());
        assert_eq!(fixture.temps(), 0);
    }

    // C: config_json_like_refuses_symlink_to_directory
    #[test]
    fn refuses_symlink_to_directory() {
        let fixture = Fixture::new();
        let sub = fixture.file("sub");
        fs::create_dir(&sub).unwrap();
        symlink(&sub, fixture.target()).unwrap();
        let _follow = Follow::root(&fixture.dir);

        assert!(!upsert(&fixture.path, &[], "owned", "true"));
        let refusal = config_edit_path_refusal(&fixture.target()).unwrap();
        assert!(refusal.contains("directory"), "{refusal}");
        assert!(is_link(&fixture.target()));
        assert_eq!(fixture.temps(), 0);
    }

    // Following a link is opt-in per writer, never a property of every
    // editor caller.
    // C: config_json_like_refuses_symlink_without_opt_in
    #[test]
    fn refuses_symlink_without_opt_in() {
        let (fixture, target) = linked();
        config_edit_path_follow_clear();
        refused(&fixture, &target, "not followed by this command");

        // An opt-in for a different root does not cover this link either.
        let elsewhere = fixture.file("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let _follow = Follow::root(&elsewhere);
        refused(
            &fixture,
            &target,
            "outside the opted-in configuration roots",
        );
    }

    // The opened file must be the one the path resolved to.
    // C: config_json_like_refuses_symlink_when_target_identity_skews
    #[test]
    fn refuses_symlink_when_target_identity_skews() {
        let (fixture, target) = linked();
        let _follow = Follow::root(&fixture.dir);
        set_identity_skew_for_test(true);

        refused(&fixture, &target, "changed while it was being checked");
    }

    // C: config_json_like_refuses_symlink_with_world_writable_parent
    #[test]
    fn refuses_symlink_with_world_writable_parent() {
        let fixture = Fixture::new();
        let dotfiles = fixture.file("dotfiles");
        let target = dotfiles.join("target.json");
        fs::create_dir(&dotfiles).unwrap();
        fs::write(&target, TARGET).unwrap();
        symlink(&target, fixture.target()).unwrap();
        fs::set_permissions(&dotfiles, fs::Permissions::from_mode(0o777))
            .unwrap();
        let _follow = Follow::root(&fixture.dir);

        refused(&fixture, &target, "writable by others");
        fs::set_permissions(&dotfiles, fs::Permissions::from_mode(0o755))
            .unwrap();
        assert!(upsert(&fixture.path, &[], "owned", "true"));
        assert!(fs::read_to_string(&target).unwrap().contains("\"owned\""));
    }

    // A link the invoking user owns, to a regular file the same user owns,
    // is edited through once the writer opted in (#1954). The link survives,
    // the staging file sits beside the target, and each edit equals the same
    // edit on a plain file.
    // C: config_json_like_follows_user_owned_symlink_in_place
    #[test]
    fn follows_user_owned_symlink_in_place() {
        let fixture = Fixture::new();
        let target = fixture.file("target.json");
        let control = fixture.file("control.json");
        let original = "{\n  // dotfiles\n  \"mcpServers\": {\n    \
                        \"keep\": {\"command\": \"x\"}\n  }\n}\n";
        fs::write(&target, original).unwrap();
        fs::write(&control, original).unwrap();
        // Relative, the way a dotfiles checkout links its files.
        symlink("target.json", fixture.target()).unwrap();
        let _follow = Follow::root(&fixture.dir);

        let seen = Rc::new(Cell::new(None));
        let record = Rc::clone(&seen);
        hook(Phase::Precommit, move |path| {
            let path = PathBuf::from(path.to_str().unwrap());
            let prefix = format!(
                "{}.cbm.tmp.",
                path.file_name().unwrap().to_str().unwrap()
            );
            let temps = fs::read_dir(path.parent().unwrap())
                .unwrap()
                .filter(|entry| {
                    let name = entry.as_ref().unwrap().file_name();
                    name.to_string_lossy().starts_with(&prefix)
                })
                .count();
            record.set(Some((path, temps)));
        });

        let path = ["mcpServers"];
        let control_path = c_path(&control);
        assert!(upsert(&fixture.path, &path, "owned", "{\"command\":\"y\"}"));
        assert!(upsert(&control_path, &path, "owned", "{\"command\":\"y\"}"));
        assert_eq!(seen.take(), Some((target.canonicalize().unwrap(), 1)));
        assert!(is_link(&fixture.target()));
        assert_eq!(
            fs::read_link(fixture.target()).unwrap(),
            Path::new("target.json")
        );
        let through = fs::read_to_string(&target).unwrap();
        assert_eq!(through, fs::read_to_string(&control).unwrap());
        assert!(through.contains("\"owned\""));
        assert!(through.contains("// dotfiles"));

        // Reading through the link sees the target, and the conditional
        // removal uninstall relies on works through the link as well.
        let document = read_document(&fixture.path).unwrap().unwrap();
        assert_eq!(document, through.as_bytes());
        remove_entry_if_unchanged(
            &fixture.path,
            &path,
            "owned",
            Some(&document),
        )
        .unwrap();
        assert!(remove(&control_path, &path, "owned"));
        let through = fs::read_to_string(&target).unwrap();
        assert_eq!(through, fs::read_to_string(&control).unwrap());
        assert!(!through.contains("\"owned\""));
        assert!(is_link(&fixture.target()));
        assert_eq!(fixture.temps(), 0);
    }

    // C: config_json_like_rejects_hard_link_without_splitting_identity
    #[test]
    fn rejects_hard_link_without_splitting_identity() {
        let fixture = Fixture::new();
        let alias = fixture.file("alias.json");
        let original = "{\"shared\":true}\n";
        fixture.write(original);
        fs::hard_link(fixture.target(), &alias).unwrap();

        assert!(!upsert(&fixture.path, &[], "owned", "true"));
        assert_eq!(fs::read_to_string(&alias).unwrap(), original);
    }

    // C: config_json_like_preserves_owner_group_and_mode
    #[test]
    fn preserves_owner_group_and_mode() {
        let fixture = Fixture::new();
        fixture.write("{\"keep\":1}\n");
        fs::set_permissions(fixture.target(), fs::Permissions::from_mode(0o640))
            .unwrap();
        let before = fs::metadata(fixture.target()).unwrap();

        assert!(upsert(&fixture.path, &[], "owned", "true"));
        let after = fs::metadata(fixture.target()).unwrap();
        assert_eq!(after.uid(), before.uid());
        assert_eq!(after.gid(), before.gid());
        assert_eq!(after.mode() & 0o7777, before.mode() & 0o7777);
    }

    // C: config_json_like_nested_array_rejects_foreign_symlink_and_hardlink
    #[test]
    fn nested_array_rejects_foreign_symlink_and_hardlink() {
        let fixture = Fixture::new();
        let original = "{options:{context_paths:[]}}\n";
        let target = fixture.file("target.json");
        fs::write(&target, original).unwrap();
        symlink(&target, fixture.target()).unwrap();
        {
            let _follow = Follow::root(&fixture.dir);
            set_invoking_uid_for_test(Some(euid() + 1));
            assert!(!add(&fixture.path, &["options"], "context_paths", "owned"));
            assert!(lookup(&fixture.path).is_err());
        }
        assert_eq!(fs::read_to_string(&target).unwrap(), original);
        fs::remove_file(fixture.target()).unwrap();

        fixture.write(original);
        fs::hard_link(fixture.target(), fixture.file("alias.json")).unwrap();
        assert!(!remove_string(
            &fixture.path,
            &["options"],
            "context_paths",
            "owned"
        ));
        assert!(lookup(&fixture.path).is_err());
        assert_eq!(fixture.read(), original);
    }
}

// C: config_json_like_supports_bom_and_common_json5_whitespace
#[test]
fn supports_bom_and_common_json5_whitespace() {
    let fixture = Fixture::new();
    fixture.write(
        "\u{feff}{\u{c}theme:'dark',\u{b}// retained\u{2028}\
         mcp:\u{a0}{servers:{}},\u{2029}}",
    );

    assert!(upsert(&fixture.path, &["mcp", "servers"], "owned", "true"));
    let content = fixture.read();
    assert!(content.starts_with('\u{feff}'));
    assert!(content.contains("// retained\u{2028}"));
    assert!(content.contains("theme:'dark'"));
    assert!(content.contains("\"owned\": true"));
}

// C: config_json_like_rejects_json5_decimal_escapes_byte_identical
#[test]
fn rejects_json5_decimal_escapes_byte_identical() {
    let fixture = Fixture::new();
    fixture.refuses("{bad:'\\8'}\n", &[], "owned", "true");
    fixture.refuses("{bad:'\\01'}\n", &[], "owned", "true");
}

// C: config_json_like_fresh_strict_upsert_replace_remove
#[test]
fn fresh_strict_upsert_replace_remove() {
    let fixture = Fixture::new();

    assert!(upsert(&fixture.path, &[], "owned", "{\"command\":\"cbm\"}"));
    assert_eq!(fixture.read(), "{\n  \"owned\": {\"command\":\"cbm\"}\n}\n");

    fixture.write("{\"keep\":1,\"owned\":false}\n");
    assert!(upsert(&fixture.path, &[], "owned", "[1,2]"));
    assert_eq!(fixture.read(), "{\"keep\":1,\"owned\":[1,2]}\n");

    assert!(remove(&fixture.path, &[], "owned"));
    let content = fixture.read();
    assert!(content.contains("\"keep\":1"));
    assert!(!content.contains("owned"));
}

// C: config_json_like_preserves_jsonc_comments
#[test]
fn preserves_jsonc_comments() {
    let fixture = Fixture::new();
    fixture.write(
        "{\n  // user preference\n  \"theme\": \"dark\",\n  \"mcpServers\": {\n    \
         /* retained server */\n    \"other\": {\"command\": \"other\"},\n  },\n}\n",
    );

    assert!(upsert(
        &fixture.path,
        &["mcpServers"],
        "codebase-memory",
        "{\"command\":\"cbm\"}"
    ));
    let content = fixture.read();
    for kept in [
        "// user preference",
        "/* retained server */",
        "\"theme\": \"dark\"",
        "\"other\": {\"command\": \"other\"}",
        "\"codebase-memory\": {\"command\":\"cbm\"}",
    ] {
        assert!(content.contains(kept), "{kept}");
    }
}

// The C case also read the entry back through the raw-entry lookup, which
// had no Rust caller and went with the C ABI. The whole-document comparison
// covers the same bytes.
// C: config_json_like_replaces_only_raw_field_in_snapshot
#[test]
fn replaces_only_raw_field_in_snapshot() {
    let fixture = Fixture::new();
    let original =
        "{mcp:{owned:{command: /* keep */ 'before', enabled: false,},},}\r\n";
    fixture.write(original);

    let snapshot = read_document(&fixture.path).unwrap().unwrap();
    assert_eq!(snapshot, original.as_bytes());
    let replace = |raw: &[u8]| {
        replace_field_raw_if_unchanged(
            &fixture.path,
            &["mcp"],
            "owned",
            "command",
            raw,
            Some(&snapshot),
        )
    };
    assert!(replace(b"  [\"after\"]  ").is_ok());
    assert!(replace(b"false").is_err());

    assert_eq!(
        fixture.read(),
        "{mcp:{owned:{command: /* keep */ [\"after\"], enabled: false,},},}\r\n"
    );
}

// C: config_json_like_openclaw_json5_nested_servers
#[test]
fn openclaw_json5_nested_servers() {
    let fixture = Fixture::new();
    fixture.write(
        "{ theme: 'dark', mcp: { servers: { other: { command: 'other' }, }, }, }",
    );
    let path = ["mcp", "servers"];

    assert!(upsert(
        &fixture.path,
        &path,
        "codebase-memory",
        "{\"command\":\"cbm\",\"args\":[]}"
    ));
    let content = fixture.read();
    assert!(content.contains("theme: 'dark'"));
    assert!(content.contains("other: { command: 'other' }"));
    assert!(content.contains("\"codebase-memory\""));

    assert!(remove(&fixture.path, &path, "codebase-memory"));
    let content = fixture.read();
    assert!(!content.contains("codebase-memory"));
    assert!(content.contains("theme: 'dark'"));
    assert!(content.contains("other: { command: 'other' }"));
}

// C: config_json_like_creates_missing_nested_path
#[test]
fn creates_missing_nested_path() {
    let fixture = Fixture::new();
    fixture.write("{\n  \"theme\": \"dark\"\n}\n");

    assert!(upsert(
        &fixture.path,
        &["mcp", "servers"],
        "codebase-memory",
        "{\"command\":\"cbm\"}"
    ));
    let content = fixture.read();
    for kept in [
        "\"theme\": \"dark\"",
        "\"mcp\": {",
        "\"servers\": {",
        "\"codebase-memory\": {\"command\":\"cbm\"}",
    ] {
        assert!(content.contains(kept), "{kept}");
    }
}

// C: config_json_like_rejects_duplicate_path_byte_identical
#[test]
fn rejects_duplicate_path_byte_identical() {
    let fixture = Fixture::new();
    fixture.refuses("{\"mcp\":{}, 'mcp':{}}\n", &["mcp"], "owned", "true");
    fixture.refuses("{\"owned\":1, owned:2}\n", &[], "owned", "3");
}

// The NULL file and NULL path arguments of the C case exist only in C.
// C: config_json_like_rejects_invalid_and_malformed_byte_identical
#[test]
fn rejects_invalid_and_malformed_byte_identical() {
    let fixture = Fixture::new();
    let keep = "{\"keep\":1}\n";
    fixture.refuses(keep, &[], "owned", "{\"broken\":}");
    fixture.refuses(keep, &[], "owned", ".5");
    fixture.refuses("{\"keep\":1 /* never closes", &[], "owned", "true");
    fixture.refuses("{\"keep\":[1,2}\n", &[], "owned", "true");
    fixture.refuses("{\"mcp\":false}\n", &["mcp"], "owned", "true");

    fixture.write(keep);
    assert!(!upsert(&fixture.path, &[], "bad\nkey", "true"));
    assert!(!upsert(&fixture.path, &["level"; 64], "owned", "true"));
    assert_eq!(fixture.read(), keep);
}

// C: config_json_like_upsert_is_byte_idempotent
#[test]
fn upsert_is_byte_idempotent() {
    let fixture = Fixture::new();
    fixture.write("{\n  \"mcp\": {}\n}\n");
    let value = "{\"command\":\"cbm\",\"args\":[\"serve\"]}";

    assert!(upsert(&fixture.path, &["mcp"], "owned", value));
    let first = fixture.read();
    assert!(upsert(&fixture.path, &["mcp"], "owned", value));
    assert_eq!(fixture.read(), first);
}

// C: config_json_like_ignores_braces_and_comments_inside_strings
#[test]
fn ignores_braces_and_comments_inside_strings() {
    let fixture = Fixture::new();
    fixture.write(
        "{\"note\":\"} // text /* text */ \\\" {\",\"mcp\":{\"servers\":{}}}\n",
    );

    assert!(upsert(
        &fixture.path,
        &["mcp", "servers"],
        "owned",
        "{\"command\":\"cbm\"}"
    ));
    let content = fixture.read();
    assert!(content.contains("} // text /* text */ \\\" {"));
    assert!(content.contains("\"owned\": {\"command\":\"cbm\"}"));
}

// C: config_json_like_handles_trailing_commas
#[test]
fn handles_trailing_commas() {
    let fixture = Fixture::new();
    fixture.write(
        "{\n  mcp: {\n    servers: {\n      other: [1, 2,],\n    },\n  },\n}\n",
    );
    let path = ["mcp", "servers"];

    assert!(upsert(&fixture.path, &path, "owned", "true"));
    let content = fixture.read();
    assert!(content.contains("other: [1, 2,]"));
    assert!(content.contains("\"owned\": true,"));

    assert!(remove(&fixture.path, &path, "owned"));
    let content = fixture.read();
    assert!(!content.contains("owned"));
    assert!(content.contains("other: [1, 2,]"));
}

// C: config_json_like_removes_first_middle_last_and_only
#[test]
fn removes_first_middle_last_and_only() {
    for (input, required) in [
        ("{\"owned\":1,\"b\":2,\"c\":3}", "\"b\":2"),
        ("{\"a\":1,\"owned\":2,\"c\":3}", "\"a\":1"),
        ("{\"a\":1,\"b\":2,\"owned\":3}", "\"b\":2"),
        ("{\"owned\":1}", "{"),
    ] {
        let fixture = Fixture::new();
        fixture.write(input);
        assert!(remove(&fixture.path, &[], "owned"));
        let content = fixture.read();
        assert!(!content.contains("owned"), "{input}");
        assert!(content.contains(required), "{input}");
        assert!(remove(&fixture.path, &[], "owned"));
    }
}

// C: config_json_like_removal_preserves_comments_and_siblings
#[test]
fn removal_preserves_comments_and_siblings() {
    let fixture = Fixture::new();
    fixture.write(
        "{\n  \"first\": 1,\n  /* keep this comment */\n  \"owned\": 2, \
         // keep this too\n  \"last\": 3\n}\n",
    );

    assert!(remove(&fixture.path, &[], "owned"));
    let content = fixture.read();
    assert!(!content.contains("owned"));
    for kept in [
        "/* keep this comment */",
        "// keep this too",
        "\"first\": 1",
        "\"last\": 3",
    ] {
        assert!(content.contains(kept), "{kept}");
    }
}

// C: config_json_like_top_level_array_unique_string
#[test]
fn top_level_array_unique_string() {
    let fixture = Fixture::new();
    fixture.write(
        "{\n  theme: 'dark',\n  instructions: [\n    '~/rules/other.md',\n    \
         // keep this user comment\n  ],\n}\n",
    );
    let owned = "~/.config/kilo/rules/codebase-memory-mcp.md";

    assert!(add(&fixture.path, &[], "instructions", owned));
    let first = fixture.read();
    assert!(first.contains("// keep this user comment"));
    assert!(first.contains("'~/rules/other.md'"));
    assert_eq!(first.matches(owned).count(), 1);

    assert!(add(&fixture.path, &[], "instructions", owned));
    assert_eq!(fixture.read(), first);

    assert!(remove_string(&fixture.path, &[], "instructions", owned));
    let removed = fixture.read();
    assert!(!removed.contains(owned));
    assert!(removed.contains("// keep this user comment"));
    assert!(removed.contains("'~/rules/other.md'"));
}

// Both lookups are at least three bytes, so the surrogate bytes reach the
// comparison instead of failing the prefix length check.
// C: config_json_like_compares_lone_surrogate_escapes
#[test]
fn compares_lone_surrogate_escapes() {
    let fixture = Fixture::new();
    fixture.write("{\"\\ud800\":0,\"key\":[\"\\udc00\",\"\\u2603\"]}\n");

    assert!(remove_string(&fixture.path, &[], "key", "\u{2603}"));
    assert_eq!(fixture.read(), "{\"\\ud800\":0,\"key\":[\"\\udc00\"]}\n");
}

// OpenHands profiles ship `"mcp_server_refs": null` (#1826). Adding a string
// replaces exactly that token with a one-element array; removal leaves an
// empty array.
// C: config_json_like_array_add_replaces_null_value_issue1826
#[test]
fn array_add_replaces_null_value_issue1826() {
    let fixture = Fixture::new();
    let document = |refs: &str| {
        format!(
            "{{\n  \"name\": \"default\",\n  \"mcp_server_refs\": {refs}, \
             // keep this user comment\n  \"tools\": [\"bash\"]\n}}\n"
        )
    };
    let name = "codebase-memory-mcp";
    fixture.write(&document("null"));

    for _ in 0..2 {
        assert!(add(&fixture.path, &[], "mcp_server_refs", name));
        assert_eq!(fixture.read(), document("[\"codebase-memory-mcp\"]"));
    }
    assert!(remove_string(&fixture.path, &[], "mcp_server_refs", name));
    assert_eq!(fixture.read(), document("[]"));

    // Only the literal null converts.
    let wrong_type = "{\"mcp_server_refs\": \"null\", \"keep\": true}\n";
    fixture.write(wrong_type);
    assert!(!add(&fixture.path, &[], "mcp_server_refs", "x"));
    assert_eq!(fixture.read(), wrong_type);
}

// The OpenHands entry carries `enabled: true` (#1826). A literal shape lets
// ownership matching require that token exactly.
// C: config_json_like_match_object_entry_literal_shape_issue1826
#[test]
fn match_object_entry_literal_shape_issue1826() {
    let field = |key, shape, expected, capture| ObjectField {
        key,
        shape,
        expected,
        required: true,
        capture,
    };
    let command = || field("command", ValueShape::String, None, true);
    let enabled = |expected, capture| {
        field("enabled", ValueShape::Literal, expected, capture)
    };
    let fields = [
        command(),
        field("transport", ValueShape::String, Some("stdio"), false),
        enabled(Some("true"), false),
    ];
    let entry = |tail: &str| {
        format!(
            "{{\"mcp_config\": {{\"codebase-memory-mcp\": {{\"transport\": \
             \"stdio\", \"command\": \"/x/cbm\"{tail}}}}}}}\n"
        )
    };
    let matched = |document: &str, fields: &[ObjectField<'_>]| {
        match_object_entry(
            document.as_bytes(),
            &["mcp_config"],
            "codebase-memory-mcp",
            fields,
        )
    };
    let ours = entry(", \"enabled\": true");

    assert_eq!(
        matched(&ours, &fields).unwrap(),
        (ObjectMatch::Match, Some(b"/x/cbm".to_vec()))
    );
    // Trivia around the token is not part of the value.
    assert_eq!(
        matched(&entry(", \"enabled\" :  true /* on */ "), &fields)
            .unwrap()
            .0,
        ObjectMatch::Match
    );
    for tail in [", \"enabled\": false", ", \"enabled\": \"true\"", ""] {
        assert_eq!(
            matched(&entry(tail), &fields).unwrap(),
            (ObjectMatch::Mismatch, None),
            "{tail}"
        );
    }

    // A literal field can neither lack its token nor be captured.
    assert!(matched(&ours, &[command(), enabled(None, false)]).is_err());
    assert!(matched(&ours, &[enabled(Some("true"), true)]).is_err());
}

// An added name follows the list's own spacing, and removing it restores the
// original bytes (#1826).
// C: config_json_like_single_line_array_round_trips_byte_for_byte_issue1826
#[test]
fn single_line_array_round_trips_byte_for_byte_issue1826() {
    let fixture = Fixture::new();
    let name = "codebase-memory-mcp";
    for (original, expected) in [
        (
            "{\"name\": \"custom\", \"mcp_server_refs\": [\"other-mcp\"]}\n",
            "{\"name\": \"custom\", \"mcp_server_refs\": [\"other-mcp\", \
             \"codebase-memory-mcp\"]}\n",
        ),
        (
            "{ \"mcp_server_refs\": [ \"other-mcp\" ] }\n",
            "{ \"mcp_server_refs\": [ \"other-mcp\", \"codebase-memory-mcp\" ] }\n",
        ),
        (
            "{\"mcp_server_refs\": [ ]}\n",
            "{\"mcp_server_refs\": [ \"codebase-memory-mcp\" ]}\n",
        ),
    ] {
        fixture.write(original);
        assert!(add(&fixture.path, &[], "mcp_server_refs", name));
        assert_eq!(fixture.read(), expected);
        assert!(remove_string(&fixture.path, &[], "mcp_server_refs", name));
        assert_eq!(fixture.read(), original);
    }
}

// C: config_json_like_top_level_array_create_escape_and_fail_closed
#[test]
fn top_level_array_create_escape_and_fail_closed() {
    let fixture = Fixture::new();
    let owned = "C:\\rules\\\"main\".md";

    assert!(add(&fixture.path, &[], "instructions", owned));
    let content = fixture.read();
    assert!(content.contains("\"instructions\": ["));
    assert!(content.contains("C:"));
    assert!(content.contains("rules"));
    assert!(remove_string(&fixture.path, &[], "instructions", owned));
    assert!(!fixture.read().contains("rules"));

    let duplicate = "{instructions:['owned', \"owned\",], keep:true}\n";
    fixture.write(duplicate);
    assert!(!add(&fixture.path, &[], "instructions", "owned"));
    assert_eq!(fixture.read(), duplicate);
    assert!(!remove_string(&fixture.path, &[], "instructions", "owned"));
    assert_eq!(fixture.read(), duplicate);

    let wrong_type = "{instructions:false, keep:true}\n";
    fixture.write(wrong_type);
    assert!(!add(&fixture.path, &[], "instructions", "owned"));
    assert_eq!(fixture.read(), wrong_type);
}

// C: config_json_like_nested_array_creates_missing_path_and_escapes
#[test]
fn nested_array_creates_missing_path_and_escapes() {
    let fixture = Fixture::new();
    let path = ["agents", "defaults", "compaction"];
    let key = "postCompactionSections";
    let owned = "Session \"memory\"\\path\nsection";

    assert!(add(&fixture.path, &path, key, owned));
    let content = fixture.read();
    for created in [
        "\"agents\": {",
        "\"defaults\": {",
        "\"compaction\": {",
        "\"postCompactionSections\": [",
        "Session \\\"memory\\\"\\\\path\\nsection",
    ] {
        assert!(content.contains(created), "{created}");
    }

    assert!(remove_string(&fixture.path, &path, key, owned));
    let content = fixture.read();
    assert!(content.contains(key));
    assert!(!content.contains("Session"));
}

// C: config_json_like_nested_array_preserves_jsonc_and_is_idempotent
#[test]
fn nested_array_preserves_jsonc_and_is_idempotent() {
    let fixture = Fixture::new();
    fixture.write(
        "{\n  // retain root comment\n  theme: 'dark',\n  options: {\n    \
         keep: true,\n    context_paths: [\n      'memory.md.bak',\n      \
         // retain array comment\n    ],\n  },\n}\n",
    );
    let path = ["options"];

    assert!(add(&fixture.path, &path, "context_paths", "memory.md"));
    let first = fixture.read();
    for kept in [
        "// retain root comment",
        "// retain array comment",
        "theme: 'dark'",
        "keep: true",
        "'memory.md.bak',",
    ] {
        assert!(first.contains(kept), "{kept}");
    }
    assert_eq!(first.matches("\"memory.md\"").count(), 1);

    assert!(add(&fixture.path, &path, "context_paths", "memory.md"));
    assert_eq!(fixture.read(), first);

    assert!(remove_string(
        &fixture.path,
        &path,
        "context_paths",
        "memory.md"
    ));
    let removed = fixture.read();
    assert!(!removed.contains("\"memory.md\""));
    assert!(removed.contains("'memory.md.bak'"));
    assert!(removed.contains("// retain array comment"));
    assert!(removed.contains("keep: true"));
}

// The NULL path arguments of the C case exist only in C.
// C: config_json_like_nested_array_fails_closed_on_ambiguous_or_invalid_paths
#[test]
fn nested_array_fails_closed_on_ambiguous_or_invalid_paths() {
    let fixture = Fixture::new();
    let path = ["options"];
    let key = "context_paths";

    for document in [
        "{options:false, keep:true}\n",
        "{options:{context_paths:[]}, options:{keep:true}}\n",
    ] {
        fixture.write(document);
        assert!(!add(&fixture.path, &path, key, "owned"));
        assert_eq!(fixture.read(), document);
    }

    let duplicate_array =
        "{options:{context_paths:['owned'], context_paths:[]}, keep:true}\n";
    fixture.write(duplicate_array);
    assert!(!remove_string(&fixture.path, &path, key, "owned"));
    assert!(!remove_string(&fixture.path, &["bad\npath"], key, "owned"));
    assert!(!add(&fixture.path, &["level"; 64], key, "owned"));
    assert_eq!(fixture.read(), duplicate_array);
}

// C: config_json_like_nested_array_rejects_precommit_content_and_identity_races
#[test]
fn nested_array_rejects_precommit_content_and_identity_races() {
    let fixture = Fixture::new();
    let path = ["options"];
    let original = "{options:{context_paths:['owned']}, keep:true}\n";
    fixture.write(original);
    race(Phase::Precommit, "{concurrent:true}\n", None);

    assert!(!add(&fixture.path, &path, "context_paths", "new"));
    assert_eq!(fixture.read(), "{concurrent:true}\n");
    assert_eq!(fixture.temps(), 0);

    fixture.write(original);
    race(
        Phase::Precommit,
        original,
        Some(fixture.file("original.json")),
    );
    assert!(!remove_string(
        &fixture.path,
        &path,
        "context_paths",
        "owned"
    ));
    assert_eq!(fixture.read(), original);
    assert!(fixture.file("original.json").exists());
    assert_eq!(fixture.temps(), 0);
}

fn string(file: &CStr) -> Result<Option<Vec<u8>>> {
    get_string_at_path(file, &["agents", "defaults"], "workspace")
}

// C: config_json_like_nested_string_lookup_decodes_json5_workspace
#[test]
fn nested_string_lookup_decodes_json5_workspace() {
    let fixture = Fixture::new();
    fixture.write(
        "{agents:{defaults:{workspace:'~\\/Open\\x43law\\u0020work\\'space'}}}\n",
    );

    assert_eq!(
        string(&fixture.path).unwrap().unwrap(),
        b"~/OpenClaw work'space"
    );
}

// C: config_json_like_nested_string_lookup_distinguishes_missing_and_fails_closed
#[test]
fn nested_string_lookup_distinguishes_missing_and_fails_closed() {
    let fixture = Fixture::new();
    assert_eq!(string(&fixture.path).unwrap(), None);

    fixture.write("{agents:{defaults:{keep:true}}}\n");
    assert_eq!(string(&fixture.path).unwrap(), None);

    for document in [
        "{agents:{defaults:{workspace:false}}}\n",
        "{agents:{defaults:{workspace:'one', workspace:'two'}}}\n",
        "{agents:{defaults:{workspace:'one'}}, agents:{defaults:{workspace:'two'}}}\n",
    ] {
        fixture.write(document);
        assert!(string(&fixture.path).is_err(), "{document}");
    }
}

fn remove_elements(
    fixture: &Fixture,
    removals: &[ElementRemoval<'_>],
) -> Result<()> {
    let expected = fixture.read();
    remove_array_elements_if_unchanged(
        &fixture.path,
        &["hooks"],
        "Event",
        removals,
        Some(expected.as_bytes()),
        |_| true,
    )
}

const fn whole(index: usize) -> ElementRemoval<'static> {
    ElementRemoval {
        index,
        nested: None,
    }
}

const fn nested(index: usize, inner: usize) -> ElementRemoval<'static> {
    ElementRemoval {
        index,
        nested: Some(("hooks", inner)),
    }
}

// no C unit test
#[test]
fn array_element_removal_keeps_every_other_byte() {
    let fixture = Fixture::new();
    for (document, removals, expected) in [
        (
            "{\n\t\"hooks\": {\n\t\t\"Event\": [\n\t\t\t{\"a\": 1}, // one\n\
             \t\t\t{\"b\": 2},\n\t\t\t{\"c\": 3}\n\t\t]\n\t}\n}\n",
            &[whole(2)][..],
            "{\n\t\"hooks\": {\n\t\t\"Event\": [\n\t\t\t{\"a\": 1}, // one\n\
             \t\t\t{\"b\": 2}\n\t\t]\n\t}\n}\n",
        ),
        // Each removal is indexed against the result of the one before.
        (
            "{\"hooks\":{\"Event\":[0, 1, 2, 3,]}}",
            &[whole(0), whole(0), whole(1)],
            "{\"hooks\":{\"Event\":[ 2,]}}",
        ),
        // The first member named `hooks` is the one edited.
        (
            "{\"hooks\":{\"Event\":[\n  {\"hooks\": [\"x\", /* y */ \"y\"], \
             \"hooks\": [\"z\"]},\n  {\"hooks\": [\"w\"]}\n]}}",
            &[nested(0, 1), nested(1, 0), whole(1)],
            "{\"hooks\":{\"Event\":[\n  {\"hooks\": [\"x\" /* y */], \
             \"hooks\": [\"z\"]}\n]}}",
        ),
    ] {
        fixture.write(document);
        remove_elements(&fixture, removals).unwrap();
        assert_eq!(fixture.read(), expected);
    }
    assert_eq!(fixture.temps(), 0);
}

// no C unit test
#[test]
fn array_element_removal_fails_closed() {
    let fixture = Fixture::new();
    let document = "{\"hooks\":{\"Event\":[{\"hooks\":[1]},2],\"Map\":{}}}";
    fixture.write(document);
    for removals in [
        &[whole(2)][..],
        &[whole(0), whole(1)],
        &[nested(0, 1)],
        // Element 1 is not an object.
        &[nested(1, 0)],
    ] {
        assert!(remove_elements(&fixture, removals).is_err());
        assert_eq!(fixture.read(), document);
    }
    for key in ["Map", "Missing"] {
        assert!(
            remove_array_elements_if_unchanged(
                &fixture.path,
                &["hooks"],
                key,
                &[whole(0)],
                Some(document.as_bytes()),
                |_| true,
            )
            .is_err()
        );
    }
    // A changed file is left alone, and no removals means no write.
    assert!(
        remove_array_elements_if_unchanged(
            &fixture.path,
            &["hooks"],
            "Event",
            &[whole(1)],
            Some(b"{}"),
            |_| true,
        )
        .is_err()
    );
    // A result the caller rejects is not written.
    assert!(
        remove_array_elements_if_unchanged(
            &fixture.path,
            &["hooks"],
            "Event",
            &[whole(1)],
            Some(document.as_bytes()),
            |edited| {
                assert_ne!(edited, document.as_bytes());
                false
            },
        )
        .is_err()
    );
    assert_eq!(fixture.read(), document);
    remove_elements(&fixture, &[]).unwrap();
    assert_eq!(fixture.read(), document);
}
