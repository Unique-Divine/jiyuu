use super::test_hooks::{Phase, hook};
use super::*;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

struct Fixture {
    dir: PathBuf,
    file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let dir = std::env::temp_dir().join(format!(
                "mori-text-editor-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            match fs::create_dir(&dir) {
                Ok(()) => {
                    return Self {
                        file: dir.join("AGENTS.md"),
                        dir,
                    };
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("{error}"),
            }
        }
    }

    fn no_staged_files(&self) {
        assert!(!fs::read_dir(&self.dir).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".cbm-text-")
        }));
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

const BEGIN: &str = "<!-- codebase-memory-mcp:start -->";
const END: &str = "<!-- codebase-memory-mcp:end -->";

fn block() -> Markers<'static> {
    Markers::new(BEGIN.as_bytes(), END.as_bytes()).unwrap()
}

#[test]
fn insert_then_remove_preserves_bom_comments_and_final_newline() {
    let fixture = Fixture::new();
    for (old, eol, separator, tail) in [
        (
            "\u{feff}# User heading\n<!-- arbitrary comment -->\n",
            "\n",
            "",
            "\n",
        ),
        ("user text", "\n", "\n", ""),
        ("a\r\nβ\r\n", "\r\n", "", "\r\n"),
        ("a\r\nβ", "\r\n", "\r\n", ""),
        (BOM, "\n", "", "\n"),
        ("", "\n", "", "\n"),
    ] {
        fs::write(&fixture.file, old).unwrap();
        let expected = format!(
            "{old}{separator}{BEGIN}{eol}one{eol}{eol}two{eol}{END}{tail}"
        );
        for _ in 0..2 {
            upsert(&fixture.file, block(), b"one\n\r\ntwo", MAX_BYTES).unwrap();
            assert_eq!(fs::read(&fixture.file).unwrap(), expected.as_bytes());
        }
        assert_eq!(
            block_status(&fixture.file, block()).unwrap(),
            Ownership::Owned
        );
        remove_block(&fixture.file, block()).unwrap();
        assert_eq!(fs::read(&fixture.file).unwrap(), old.as_bytes());
    }
    fixture.no_staged_files();
}

#[test]
fn replace_preserves_mixed_line_endings_outside_owned_block() {
    let fixture = Fixture::new();
    let original = format!("head\n{BEGIN}\r\nold\r\n{END}\r\ntail\n");
    let expected = format!("head\n{BEGIN}\r\nnew\r\n{END}\r\ntail\n");
    fs::write(&fixture.file, original).unwrap();
    upsert(&fixture.file, block(), b"new", expected.len()).unwrap();
    assert_eq!(fs::read(&fixture.file).unwrap(), expected.as_bytes());
    assert!(upsert(&fixture.file, block(), b"new", expected.len() - 1).is_err());
    assert_eq!(fs::read(&fixture.file).unwrap(), expected.as_bytes());
    remove_block(&fixture.file, block()).unwrap();
    assert_eq!(fs::read(&fixture.file).unwrap(), b"head\ntail\n");
}

#[test]
fn ambiguous_markers_and_invalid_text_leave_every_byte_in_place() {
    let fixture = Fixture::new();
    for original in [
        format!("{BEGIN}\n"),
        format!("{END}\n"),
        format!("{END}\n{BEGIN}"),
        format!("{BEGIN}\n{BEGIN}\n{END}\n"),
        format!("prefix {BEGIN}\n{END}\n"),
        format!("{BEGIN}\ninline {END} text\n{END}\n"),
    ] {
        fs::write(&fixture.file, &original).unwrap();
        assert!(upsert(&fixture.file, block(), b"new", MAX_BYTES).is_err());
        assert!(remove_block(&fixture.file, block()).is_err());
        assert!(block_status(&fixture.file, block()).is_err());
        assert_eq!(fs::read(&fixture.file).unwrap(), original.as_bytes());
    }
    for original in [
        b"a\xc0\xaf".as_slice(),
        b"a\xc2\x85",
        b"a\0",
        b"a\r",
        b"a\xef\xbb\xbf",
    ] {
        fs::write(&fixture.file, original).unwrap();
        assert!(
            write_document(&fixture.file, b"new", Write::Overwrite).is_err()
        );
        assert_eq!(fs::read(&fixture.file).unwrap(), original);
    }
    assert!(Markers::new(b"marker", b"longer marker").is_err());
    assert!(Markers::new(b"begin\n", b"end").is_err());
    fs::write(&fixture.file, b"keep").unwrap();
    assert!(
        upsert(&fixture.file, block(), BEGIN.as_bytes(), MAX_BYTES).is_err()
    );
    assert_eq!(fs::read(&fixture.file).unwrap(), b"keep");
    fixture.no_staged_files();
}

#[test]
fn probes_preserve_foreign_content_and_missing_documents() {
    let fixture = Fixture::new();
    assert_eq!(
        block_status(&fixture.file, block()).unwrap(),
        Ownership::Owned
    );
    assert_eq!(
        document_status(&fixture.file, b"current", &[]).unwrap(),
        Ownership::Owned
    );
    assert!(!fixture.file.exists());
    fs::write(&fixture.file, "\u{feff}\t \r\n").unwrap();
    assert_eq!(
        block_status(&fixture.file, block()).unwrap(),
        Ownership::Owned
    );
    fs::write(&fixture.file, "export default {}").unwrap();
    assert_eq!(
        block_status(&fixture.file, block()).unwrap(),
        Ownership::Foreign
    );
    assert_eq!(
        document_status(&fixture.file, b"current", &[]).unwrap(),
        Ownership::Foreign
    );
    assert_eq!(fs::read(&fixture.file).unwrap(), b"export default {}");
}

#[test]
fn conditional_create_and_exact_migration_use_byte_snapshots() {
    let fixture = Fixture::new();
    let path = &fixture.file;
    let current = b"name: mori\ntier: verify\n";
    let released: &[&[u8]] = &[b"name: mori\n", b"name: mori\r\n"];
    write_document(path, b"", Write::IfUnchanged(None)).unwrap();
    assert!(!path.exists());
    write_document(path, released[1], Write::IfUnchanged(None)).unwrap();
    assert!(write_document(path, current, Write::IfUnchanged(None)).is_err());
    assert!(
        write_document(path, current, Write::IfUnchanged(Some(released[0])))
            .is_err()
    );
    assert_eq!(
        document_status(path, current, released).unwrap(),
        Ownership::Owned
    );
    assert_eq!(
        migrate(path, current, released, None).unwrap(),
        Ownership::Owned
    );
    assert_eq!(fs::read(path).unwrap(), current);
    fs::write(path, b"").unwrap();
    assert!(write_document(path, current, Write::IfUnchanged(None)).is_err());
    write_document(path, b"foreign", Write::IfUnchanged(Some(b""))).unwrap();
    assert_eq!(
        migrate(path, current, released, None).unwrap(),
        Ownership::Foreign
    );
    assert_eq!(
        remove_document(path, current, released).unwrap(),
        Ownership::Foreign
    );
    assert_eq!(fs::read(path).unwrap(), b"foreign");
    fs::write(path, released[0]).unwrap();
    assert_eq!(
        remove_document(path, current, released).unwrap(),
        Ownership::Owned
    );
    assert!(!path.exists());
    assert_eq!(
        remove_document(path, current, released).unwrap(),
        Ownership::Owned
    );
}

#[test]
fn oversized_and_non_regular_documents_are_refused() {
    let fixture = Fixture::new();
    fs::File::create(&fixture.file)
        .unwrap()
        .set_len(MAX_BYTES as u64 + 1)
        .unwrap();
    assert!(write_document(&fixture.file, b"valid", Write::Overwrite).is_err());
    assert_eq!(
        fs::metadata(&fixture.file).unwrap().len(),
        MAX_BYTES as u64 + 1
    );
    fs::remove_file(&fixture.file).unwrap();
    fs::create_dir(&fixture.file).unwrap();
    assert!(write_document(&fixture.file, b"valid", Write::Overwrite).is_err());
}

#[test]
fn stale_destination_and_missing_target_races_preserve_the_winner() {
    for (phase, initial) in
        [(Phase::Precommit, None), (Phase::Prepublish, Some(b"old"))]
    {
        let fixture = Fixture::new();
        let backup = fixture.dir.join("previous");
        if let Some(old) = initial {
            fs::write(&fixture.file, old).unwrap();
        }
        hook(phase, move |path| {
            if initial.is_some() {
                fs::rename(path, backup).unwrap();
            }
            fs::write(path, b"winner").unwrap();
        });
        assert!(
            write_document(&fixture.file, b"new", Write::Overwrite).is_err()
        );
        assert_eq!(fs::read(&fixture.file).unwrap(), b"winner");
        fixture.no_staged_files();
    }
}

#[test]
fn exact_delete_rechecks_identity_even_for_identical_bytes() {
    let fixture = Fixture::new();
    let backup = fixture.dir.join("previous");
    fs::write(&fixture.file, b"owned").unwrap();
    hook(Phase::Prepublish, move |path| {
        fs::rename(path, backup).unwrap();
        fs::write(path, b"owned").unwrap();
    });
    assert!(remove_document(&fixture.file, b"owned", &[]).is_err());
    assert_eq!(fs::read(&fixture.file).unwrap(), b"owned");
}

#[test]
fn replaced_staging_file_is_rejected_even_for_identical_bytes() {
    let fixture = Fixture::new();
    let backup = fixture.dir.join("previous");
    let saved = backup.clone();
    hook(Phase::TempClosed, move |staged| {
        fs::rename(staged, saved).unwrap();
        fs::write(staged, b"owned").unwrap();
    });
    assert!(write_document(&fixture.file, b"owned", Write::Overwrite).is_err());
    assert!(!fixture.file.exists());
    assert_eq!(fs::read(backup).unwrap(), b"owned");
    fixture.no_staged_files();
}

#[cfg(unix)]
mod unix {
    use super::*;
    use crate::clients::{
        config_edit_path_follow_add_root, config_edit_path_follow_clear,
        set_invoking_uid_for_test,
    };
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    struct FollowRoot;

    impl FollowRoot {
        fn add(path: &Path) -> Self {
            config_edit_path_follow_add_root(path).unwrap();
            Self
        }
    }

    impl Drop for FollowRoot {
        fn drop(&mut self) {
            config_edit_path_follow_clear();
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o777
    }

    fn chmod(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn publication_preserves_mode_and_updates_executable_mode_atomically() {
        let fixture = Fixture::new();
        fs::write(&fixture.file, b"old").unwrap();
        fs::set_permissions(&fixture.file, fs::Permissions::from_mode(0o640))
            .unwrap();
        let initial = fs::metadata(&fixture.file).unwrap();
        write_document(&fixture.file, b"current", Write::Overwrite).unwrap();
        let preserved = fs::metadata(&fixture.file).unwrap();
        assert_eq!(
            (preserved.mode(), preserved.uid(), preserved.gid()),
            (initial.mode(), initial.uid(), initial.gid())
        );

        let path = &fixture.file;
        migrate(path, b"current", &[], Some(0o755)).unwrap();
        let installed = fs::metadata(path).unwrap();
        assert_eq!(installed.mode() & 0o777, 0o755);
        assert_ne!(installed.ino(), preserved.ino());
        migrate(path, b"current", &[], Some(0o755)).unwrap();
        assert_eq!(fs::metadata(path).unwrap().ino(), installed.ino());
        assert!(migrate(path, b"current", &[], Some(0o200)).is_err());
        assert!(migrate(path, b"current", &[], Some(0o4755)).is_err());
        assert_eq!(fs::read(path).unwrap(), b"current");
    }

    #[test]
    fn managed_edits_follow_only_opted_in_symlinks_and_exact_remove_unlinks_alias()
     {
        let fixture = Fixture::new();
        let referent = fixture.dir.join("notes");
        fs::write(&referent, b"user notes").unwrap();
        symlink("notes", &fixture.file).unwrap();
        assert!(upsert(&fixture.file, block(), b"owned", MAX_BYTES).is_err());
        let _root = FollowRoot::add(&fixture.dir);
        upsert(&fixture.file, block(), b"owned", MAX_BYTES).unwrap();
        assert_eq!(fs::read_link(&fixture.file).unwrap(), Path::new("notes"));
        assert_eq!(
            fs::read(&referent).unwrap(),
            format!("user notes\n{BEGIN}\nowned\n{END}").as_bytes()
        );
        remove_block(&fixture.file, block()).unwrap();
        assert_eq!(fs::read(&referent).unwrap(), b"user notes");
        assert_eq!(
            remove_document(&fixture.file, b"user notes", &[]).unwrap(),
            Ownership::Owned
        );
        assert!(fs::symlink_metadata(&fixture.file).is_err());
        assert_eq!(fs::read(&referent).unwrap(), b"user notes");
        fixture.no_staged_files();
    }

    #[test]
    fn swapped_symlink_does_not_publish_to_either_target() {
        let fixture = Fixture::new();
        let original = fixture.dir.join("first");
        let winner = fixture.dir.join("second");
        fs::write(&original, b"one").unwrap();
        fs::write(&winner, b"two").unwrap();
        symlink("first", &fixture.file).unwrap();
        let _root = FollowRoot::add(&fixture.dir);
        hook(Phase::Prepublish, |path| {
            fs::remove_file(path).unwrap();
            symlink("second", path).unwrap();
        });
        assert!(
            write_document(&fixture.file, b"updated", Write::Overwrite).is_err()
        );
        assert_eq!(fs::read(&original).unwrap(), b"one");
        assert_eq!(fs::read(&winner).unwrap(), b"two");
        fixture.no_staged_files();
    }

    #[test]
    fn hard_links_fifos_and_privileged_modes_are_refused() {
        let fixture = Fixture::new();
        let alias = fixture.dir.join("alias");
        fs::write(&fixture.file, b"keep").unwrap();
        fs::hard_link(&fixture.file, &alias).unwrap();
        assert!(
            write_document(&fixture.file, b"new", Write::Overwrite).is_err()
        );
        fs::remove_file(alias).unwrap();
        fs::set_permissions(&fixture.file, fs::Permissions::from_mode(0o4755))
            .unwrap();
        assert!(
            write_document(&fixture.file, b"new", Write::Overwrite).is_err()
        );
        assert_eq!(fs::read(&fixture.file).unwrap(), b"keep");
        fs::remove_file(&fixture.file).unwrap();
        let path = CString::new(fixture.file.as_os_str().as_bytes()).unwrap();
        // SAFETY: path is NUL-terminated.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        assert!(
            write_document(&fixture.file, b"new", Write::Overwrite).is_err()
        );
        fixture.no_staged_files();
    }

    // C: config_text_rejects_non_regular_paths (FIFO half)
    #[test]
    fn fifo_is_refused_for_a_managed_block() {
        let fixture = Fixture::new();
        let path = CString::new(fixture.file.as_os_str().as_bytes()).unwrap();
        // SAFETY: path is NUL-terminated.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        assert!(upsert_block(&fixture.file, b"owned").is_err());
        fixture.no_staged_files();
    }

    // C: config_text_rejects_invalid_path_bytes
    #[test]
    fn invalid_path_bytes_are_refused_before_any_write() {
        let fixture = Fixture::new();
        for name in [
            b"config-\n.md".as_slice(),
            b"config-\xc2\x85.md",
            b"config-\xef\xbb\xbf.md",
        ] {
            let path = fixture.dir.join(std::ffi::OsStr::from_bytes(name));
            assert!(upsert_block(&path, b"owned").is_err());
            assert!(block_status(&path, block()).is_err());
            assert!(fs::symlink_metadata(&path).is_err());
        }
    }

    // APFS refuses to create a name that is not UTF-8.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn non_utf8_file_names_are_accepted() {
        let fixture = Fixture::new();
        let path = fixture
            .dir
            .join(std::ffi::OsStr::from_bytes(b"config-\xff.md"));
        upsert_block(&path, b"owned").unwrap();
        assert_eq!(block_status(&path, block()).unwrap(), Ownership::Owned);
        assert!(
            fs::read(&path)
                .unwrap()
                .windows(5)
                .any(|part| part == b"owned")
        );
        remove_block(&path, block()).unwrap();
        assert!(fs::read(&path).unwrap().is_empty());
    }

    // C: config_text_rejects_links_privileged_mode_and_preserves_metadata
    #[test]
    fn links_and_privileged_modes_are_refused_and_metadata_is_preserved() {
        let fixture = Fixture::new();
        let path = &fixture.file;
        let target = fixture.dir.join("target.md");
        let alias = fixture.dir.join("alias.md");
        fs::write(&target, "target\n").unwrap();
        symlink(&target, path).unwrap();
        // A link owned by someone else (the seam moves the observer).
        {
            let _root = FollowRoot::add(&fixture.dir);
            // SAFETY: geteuid has no preconditions.
            set_invoking_uid_for_test(Some(unsafe { libc::geteuid() } + 1));
            let write = write_document(path, b"owned\n", Write::Overwrite);
            let migrated = migrate(path, b"owned\n", &[], Some(0o755));
            set_invoking_uid_for_test(None);
            assert!(write.is_err());
            assert!(migrated.is_err());
        }
        assert_eq!(fs::read(&target).unwrap(), b"target\n");
        fs::remove_file(path).unwrap();

        fs::write(path, "shared\n").unwrap();
        fs::hard_link(path, &alias).unwrap();
        assert!(upsert_block(path, b"owned").is_err());
        assert!(migrate(path, b"owned\n", &[], Some(0o755)).is_err());
        fs::remove_file(&alias).unwrap();

        chmod(path, 0o4755);
        if fs::metadata(path).unwrap().mode() & 0o4000 != 0 {
            assert!(write_document(path, b"owned\n", Write::Overwrite).is_err());
        }
        chmod(path, 0o640);
        let before = fs::metadata(path).unwrap();
        write_document(path, b"owned\n", Write::Overwrite).unwrap();
        let after = fs::metadata(path).unwrap();
        assert_eq!(after.mode() & 0o777, before.mode() & 0o777);
        assert_eq!((after.uid(), after.gid()), (before.uid(), before.gid()));
        fixture.no_staged_files();
    }

    // C: config_text_follows_user_owned_symlink_in_place
    #[test]
    fn user_owned_symlink_is_edited_in_place_like_a_plain_file() {
        let fixture = Fixture::new();
        let path = &fixture.file;
        let target = fixture.dir.join("target.md");
        let control = fixture.dir.join("control.md");
        fs::write(&target, "# user notes\n").unwrap();
        fs::write(&control, "# user notes\n").unwrap();
        symlink("target.md", path).unwrap();
        let _root = FollowRoot::add(&fixture.dir);
        let is_link =
            || fs::symlink_metadata(path).unwrap().file_type().is_symlink();

        upsert_block(path, b"owned").unwrap();
        upsert_block(&control, b"owned").unwrap();
        assert!(is_link());
        let through = fs::read_to_string(&target).unwrap();
        assert_eq!(through, fs::read_to_string(&control).unwrap());
        assert!(through.contains("owned"));

        remove_block(path, block()).unwrap();
        remove_block(&control, block()).unwrap();
        assert!(is_link());
        let through = fs::read_to_string(&target).unwrap();
        assert_eq!(through, fs::read_to_string(&control).unwrap());
        assert!(!through.contains("owned"));
        fixture.no_staged_files();
    }

    // C: config_text_owned_document_mode_publishes_exact_bytes_atomically
    #[test]
    fn owned_document_mode_publishes_exact_bytes_atomically() {
        let fixture = Fixture::new();
        let path = &fixture.file;
        let current = b"#!/bin/sh\necho current\n";
        let released: &[&[u8]] = &[b"#!/bin/sh\necho released\n"];
        let foreign = b"#!/bin/sh\necho foreign\n";
        let install = || migrate(path, current, released, Some(0o755)).unwrap();
        let inode = || fs::metadata(path).unwrap().ino();

        assert_eq!(install(), Ownership::Owned);
        assert_eq!(mode(path), 0o755);
        // SAFETY: geteuid has no preconditions.
        assert_eq!(fs::metadata(path).unwrap().uid(), unsafe {
            libc::geteuid()
        });
        assert_eq!(fs::read(path).unwrap(), current);
        let stable = inode();
        assert_eq!(install(), Ownership::Owned);
        assert_eq!(inode(), stable);

        chmod(path, 0o600);
        let before = inode();
        assert_eq!(install(), Ownership::Owned);
        assert_eq!(mode(path), 0o755);
        assert_ne!(inode(), before);
        assert_eq!(fs::read(path).unwrap(), current);

        fs::write(path, released[0]).unwrap();
        chmod(path, 0o640);
        assert_eq!(install(), Ownership::Owned);
        assert_eq!(mode(path), 0o755);
        assert_eq!(fs::read(path).unwrap(), current);

        fs::write(path, foreign).unwrap();
        chmod(path, 0o640);
        assert_eq!(install(), Ownership::Foreign);
        assert_eq!(mode(path), 0o640);
        assert_eq!(fs::read(path).unwrap(), foreign);
        fixture.no_staged_files();
    }

    // C: config_text_owned_document_mode_rejects_prepublish_replacement
    #[test]
    fn owned_document_mode_rejects_prepublish_replacement() {
        let fixture = Fixture::new();
        let path = &fixture.file;
        let backup = fixture.dir.join("original.sh");
        let current = b"#!/bin/sh\necho current\n";
        let winner = b"#!/bin/sh\necho winner\n";
        fs::write(path, current).unwrap();
        chmod(path, 0o600);

        let ran = replace_at(Phase::Prepublish, Some(backup.clone()), winner);
        assert!(migrate(path, current, &[], Some(0o755)).is_err());

        assert!(ran.get());
        assert_eq!(fs::read(path).unwrap(), winner);
        assert_eq!(mode(path) & 0o111, 0);
        fixture.no_staged_files();
        fs::remove_file(backup).unwrap();
    }

    // C: config_text_owned_document_mode_rejects_closed_temp_replacement
    #[test]
    fn owned_document_mode_rejects_closed_temp_replacement() {
        let fixture = Fixture::new();
        let path = &fixture.file;
        let backup = fixture.dir.join("original-temp");
        let current = b"#!/bin/sh\necho current\n";

        let ran = Rc::new(Cell::new(false));
        let (seen, saved) = (ran.clone(), backup.clone());
        hook(Phase::TempClosed, move |staged| {
            fs::rename(staged, saved).unwrap();
            fs::write(staged, current).unwrap();
            chmod(staged, 0o644);
            seen.set(true);
        });
        assert!(migrate(path, current, &[], Some(0o755)).is_err());

        assert!(ran.get());
        assert!(!path.exists());
        assert_eq!(fs::read(&backup).unwrap(), current);
        assert_eq!(mode(&backup), 0o755);
    }
}

// The cases of the retired C suite tests/test_config_text_edit.c. Each C
// entry point was one call into the functions used here: status 0 is `Ok`
// (or `Ownership::Owned`), 1 is `Ownership::Foreign`, and -1 is `Err`.

use std::cell::Cell;
use std::rc::Rc;

fn upsert_block(path: &Path, owned: &[u8]) -> io::Result<()> {
    upsert(path, block(), owned, MAX_BYTES)
}

fn write_owned(path: &Path, owned: &[u8]) -> io::Result<()> {
    write_document(path, owned, Write::Overwrite)
}

/// At `phase`, replace the published path with `content`, first moving the
/// old file to `backup` when one is named. The flag reports that it ran.
fn replace_at(
    phase: Phase,
    backup: Option<PathBuf>,
    content: &'static [u8],
) -> Rc<Cell<bool>> {
    let ran = Rc::new(Cell::new(false));
    let seen = ran.clone();
    hook(phase, move |path| {
        if let Some(backup) = backup {
            fs::rename(path, backup).unwrap();
        }
        fs::write(path, content).unwrap();
        seen.set(true);
    });
    ran
}

// C: config_text_managed_insert_preserves_bom_comments_and_is_idempotent
#[test]
fn managed_insert_preserves_bom_comments_and_is_idempotent() {
    let fixture = Fixture::new();
    let original = "\u{feff}# User heading\n<!-- arbitrary comment -->\n";
    let expected =
        format!("{original}{BEGIN}\nUse search_graph first.\n{END}\n");
    fs::write(&fixture.file, original).unwrap();
    for _ in 0..2 {
        upsert_block(&fixture.file, b"Use search_graph first.\n").unwrap();
        assert_eq!(fs::read(&fixture.file).unwrap(), expected.as_bytes());
    }
    fixture.no_staged_files();
}

// C: config_text_managed_replace_preserves_crlf_surroundings
#[test]
fn managed_replace_preserves_crlf_surroundings() {
    let fixture = Fixture::new();
    let original = format!("before\r\n{BEGIN}\r\nold\r\n{END}\r\nafter\r\n");
    let expected =
        format!("before\r\n{BEGIN}\r\nnew one\r\nnew two\r\n{END}\r\nafter\r\n");
    fs::write(&fixture.file, original).unwrap();
    upsert_block(&fixture.file, b"new one\nnew two").unwrap();
    assert_eq!(fs::read(&fixture.file).unwrap(), expected.as_bytes());
}

// C: config_text_managed_no_final_newline_round_trip
#[test]
fn managed_block_round_trips_a_document_without_a_final_newline() {
    let fixture = Fixture::new();
    fs::write(&fixture.file, "user text").unwrap();
    upsert_block(&fixture.file, b"owned").unwrap();
    assert_eq!(
        fs::read(&fixture.file).unwrap(),
        format!("user text\n{BEGIN}\nowned\n{END}").as_bytes()
    );
    remove_block(&fixture.file, block()).unwrap();
    assert_eq!(fs::read(&fixture.file).unwrap(), b"user text");
}

// C: config_text_managed_remove_preserves_user_bytes
#[test]
fn managed_remove_preserves_user_bytes() {
    let fixture = Fixture::new();
    let original = format!("alpha\n{BEGIN}\nowned\n{END}\nomega\n");
    fs::write(&fixture.file, original).unwrap();
    for _ in 0..2 {
        remove_block(&fixture.file, block()).unwrap();
        assert_eq!(fs::read(&fixture.file).unwrap(), b"alpha\nomega\n");
    }
}

// C: config_text_managed_malformed_markers_fail_closed
#[test]
fn managed_malformed_markers_fail_closed() {
    let fixture = Fixture::new();
    for original in [
        format!("{BEGIN}\nowned\n"),
        format!("{END}\n"),
        format!("{BEGIN}\n{BEGIN}\n{END}\n{END}\n"),
        format!("{BEGIN}\n{END}\n{BEGIN}\n{END}\n"),
        format!("prefix {BEGIN} suffix\n"),
        format!("{BEGIN}\ninside {END} text\n{END}\n"),
    ] {
        fs::write(&fixture.file, &original).unwrap();
        assert!(upsert_block(&fixture.file, b"new").is_err());
        assert_eq!(fs::read(&fixture.file).unwrap(), original.as_bytes());
        assert!(remove_block(&fixture.file, block()).is_err());
        assert_eq!(fs::read(&fixture.file).unwrap(), original.as_bytes());
    }
}

// C: config_text_managed_rejects_unsafe_markers_and_owned_content
#[test]
fn managed_rejects_unsafe_markers_and_owned_content() {
    let fixture = Fixture::new();
    fs::write(&fixture.file, "keep\n").unwrap();
    for owned in [format!("nested {BEGIN}"), format!("nested {END}")] {
        assert!(upsert_block(&fixture.file, owned.as_bytes()).is_err());
    }
    assert!(Markers::new(b"same", b"same").is_err());
    assert!(Markers::new(b"bad\nmarker", END.as_bytes()).is_err());
    assert!(upsert_block(&fixture.file, b"bad\x01text").is_err());
    assert_eq!(fs::read(&fixture.file).unwrap(), b"keep\n");
}

// C: config_text_managed_block_status_reports_foreign_module. The C case
// also passed a NULL path, which only the removed C entry point checked.
#[test]
fn managed_block_status_reports_foreign_module() {
    let fixture = Fixture::new();
    let path = &fixture.file;
    let status = || block_status(path, block());

    // No file yet, an empty file, and a whitespace-only file are writable.
    assert_eq!(status().unwrap(), Ownership::Owned);
    fs::write(path, "").unwrap();
    assert_eq!(status().unwrap(), Ownership::Owned);
    fs::write(path, "  \n\t\n").unwrap();
    assert_eq!(status().unwrap(), Ownership::Owned);

    // Our own block refreshes in place.
    upsert_block(path, b"owned").unwrap();
    assert_eq!(status().unwrap(), Ownership::Owned);

    // A module without markers is the user's.
    fs::write(
        path,
        "import { spawn } from 'node:child_process';\n\
         export default { id: 'codebase-memory-augment', setup() {} };\n",
    )
    .unwrap();
    assert_eq!(status().unwrap(), Ownership::Foreign);

    // Unbalanced markers and malformed marker arguments are unsafe states.
    fs::write(path, format!("{BEGIN}\nowned\n")).unwrap();
    assert!(status().is_err());
    assert!(Markers::new(b"same", b"same").is_err());
}

// The create-only and ensure write modes of the C case had no Rust caller
// and went with the C ABI.
// C: config_text_owned_document_write_remove_exact_only
#[test]
fn owned_document_write_remove_exact_only() {
    let fixture = Fixture::new();
    let path = &fixture.file;
    let owned = b"# Managed\n\nUse the graph.\n";
    let user = b"# User changed this\n";
    let remove = || remove_document(path, owned, &[]).unwrap();

    write_owned(path, owned).unwrap();
    assert_eq!(fs::read(path).unwrap(), owned);
    fs::write(path, user).unwrap();
    assert_eq!(remove(), Ownership::Foreign);
    assert_eq!(fs::read(path).unwrap(), user);
    write_owned(path, owned).unwrap();
    assert_eq!(remove(), Ownership::Owned);
    assert_eq!(remove(), Ownership::Owned);
}

// C: config_text_owned_document_migrates_exact_releases_only
#[test]
fn owned_document_migrates_exact_releases_only() {
    let fixture = Fixture::new();
    let path = &fixture.file;
    let current = b"name: codebase-memory\ntier: verify\n";
    let released: &[&[u8]] = &[
        b"name: codebase-memory\n",
        b"name: codebase-memory\nlegacy: 2\n",
    ];
    let modified = b"name: codebase-memory\nuser-note: keep\n";

    assert_eq!(
        migrate(path, current, released, None).unwrap(),
        Ownership::Owned
    );
    assert_eq!(fs::read(path).unwrap(), current);

    fs::write(path, released[1]).unwrap();
    assert_eq!(
        migrate(path, current, released, None).unwrap(),
        Ownership::Owned
    );
    assert_eq!(fs::read(path).unwrap(), current);

    fs::write(path, modified).unwrap();
    assert_eq!(
        migrate(path, current, released, None).unwrap(),
        Ownership::Foreign
    );
    assert_eq!(fs::read(path).unwrap(), modified);
    for mode in [0o4755, 0o200] {
        assert!(migrate(path, current, released, Some(mode)).is_err());
        assert_eq!(fs::read(path).unwrap(), modified);
    }

    assert_eq!(
        remove_document(path, current, released).unwrap(),
        Ownership::Foreign
    );
    assert_eq!(fs::read(path).unwrap(), modified);
    fs::write(path, released[0]).unwrap();
    assert_eq!(
        remove_document(path, current, released).unwrap(),
        Ownership::Owned
    );
    assert!(!path.exists());
}

// C: config_text_rejects_invalid_utf8_and_controls
#[test]
fn invalid_utf8_and_controls_are_rejected() {
    let fixture = Fixture::new();
    let path = &fixture.file;
    let invalid_utf8 = b"keep\xc0\xaf\n";
    let c1_control = b"keep\xc2\x85\n";
    let nul_byte = b"keep\0x\n";

    fs::write(path, invalid_utf8).unwrap();
    assert!(upsert_block(path, b"owned").is_err());
    assert_eq!(fs::read(path).unwrap(), invalid_utf8);
    fs::write(path, c1_control).unwrap();
    assert!(write_owned(path, b"replacement\n").is_err());
    assert_eq!(fs::read(path).unwrap(), c1_control);
    fs::write(path, nul_byte).unwrap();
    assert!(remove_block(path, block()).is_err());
    assert_eq!(fs::read(path).unwrap(), nul_byte);
    assert!(write_owned(path, b"bad\x7ftext").is_err());
}

// C: config_text_rejects_oversized_existing_file
#[test]
fn oversized_existing_file_is_rejected() {
    let fixture = Fixture::new();
    fs::write(&fixture.file, vec![b'a'; MAX_BYTES + 1]).unwrap();
    assert!(upsert_block(&fixture.file, b"owned").is_err());
    assert_eq!(
        fs::metadata(&fixture.file).unwrap().len(),
        MAX_BYTES as u64 + 1
    );
}

// C: config_text_rejects_non_regular_paths (directory half; the FIFO half is
// unix::fifo_is_refused_for_a_managed_block)
#[test]
fn directory_is_refused_for_an_owned_document() {
    let fixture = Fixture::new();
    fs::create_dir(&fixture.file).unwrap();
    assert!(write_owned(&fixture.file, b"owned\n").is_err());
    fs::remove_dir(&fixture.file).unwrap();
    fixture.no_staged_files();
}

// C: config_text_rejects_stale_content_and_identity
#[test]
fn stale_content_and_identity_are_rejected() {
    let fixture = Fixture::new();
    let path = &fixture.file;
    let backup = fixture.dir.join("original.md");

    fs::write(path, "keep\n").unwrap();
    let ran = replace_at(Phase::Precommit, None, b"concurrent\n");
    assert!(upsert_block(path, b"owned").is_err());
    assert!(ran.get());
    assert_eq!(fs::read(path).unwrap(), b"concurrent\n");
    fixture.no_staged_files();

    fs::write(path, "keep\n").unwrap();
    let ran = replace_at(Phase::Precommit, Some(backup.clone()), b"keep\n");
    assert!(write_owned(path, b"owned\n").is_err());
    assert!(ran.get());
    assert_eq!(fs::read(path).unwrap(), b"keep\n");
    fs::remove_file(backup).unwrap();
    fixture.no_staged_files();
}

// C: config_text_missing_target_race_does_not_replace_winner
#[test]
fn missing_target_race_does_not_replace_winner() {
    let fixture = Fixture::new();
    let ran = replace_at(Phase::Precommit, None, b"winner\n");
    assert!(write_owned(&fixture.file, b"owned\n").is_err());
    assert!(ran.get());
    assert_eq!(fs::read(&fixture.file).unwrap(), b"winner\n");
    fixture.no_staged_files();
}

// C: config_text_exact_remove_rechecks_stale_snapshot
#[test]
fn exact_remove_rechecks_stale_snapshot() {
    let fixture = Fixture::new();
    fs::write(&fixture.file, "owned\n").unwrap();
    let ran = replace_at(Phase::Precommit, None, b"winner\n");
    assert!(remove_document(&fixture.file, b"owned\n", &[]).is_err());
    assert!(ran.get());
    assert_eq!(fs::read(&fixture.file).unwrap(), b"winner\n");
}

// C: config_text_existing_target_swap_after_check_preserves_winner
#[test]
fn existing_target_swap_after_check_preserves_winner() {
    let fixture = Fixture::new();
    let backup = fixture.dir.join("original.md");
    fs::write(&fixture.file, "keep\n").unwrap();
    let ran = replace_at(Phase::Prepublish, Some(backup.clone()), b"winner\n");
    assert!(write_owned(&fixture.file, b"owned\n").is_err());
    assert!(ran.get());
    assert_eq!(fs::read(&fixture.file).unwrap(), b"winner\n");
    fixture.no_staged_files();
    fs::remove_file(backup).unwrap();
}

// C: config_text_exact_remove_swap_after_check_preserves_winner
#[test]
fn exact_remove_swap_after_check_preserves_winner() {
    let fixture = Fixture::new();
    let backup = fixture.dir.join("original.md");
    fs::write(&fixture.file, "owned\n").unwrap();
    let ran = replace_at(Phase::Prepublish, Some(backup.clone()), b"winner\n");
    assert!(remove_document(&fixture.file, b"owned\n", &[]).is_err());
    assert!(ran.get());
    assert_eq!(fs::read(&fixture.file).unwrap(), b"winner\n");
    fs::remove_file(backup).unwrap();
}

// C: config_text_write_owned_document_if_unchanged_rejects_stale_snapshot
#[test]
fn write_if_unchanged_rejects_stale_snapshot() {
    let fixture = Fixture::new();
    let path = &fixture.file;
    let original = b"name: Continue\n";
    let updated =
        b"name: Continue\nmcpServers:\n  - name: codebase-memory-mcp\n";
    let winner = b"name: Continue\nuser-setting: preserved\n";
    fs::write(path, original).unwrap();
    write_document(path, updated, Write::IfUnchanged(Some(original))).unwrap();
    assert_eq!(fs::read(path).unwrap(), updated);

    fs::write(path, winner).unwrap();
    assert!(
        write_document(path, updated, Write::IfUnchanged(Some(original)))
            .is_err()
    );
    assert_eq!(fs::read(path).unwrap(), winner);

    assert!(write_document(path, updated, Write::IfUnchanged(None)).is_err());
    assert_eq!(fs::read(path).unwrap(), winner);
    fixture.no_staged_files();
}

// C: config_text_windows_path_byte_limit. Not run on Linux.
#[cfg(windows)]
#[test]
fn windows_path_byte_limit() {
    for length in [4095usize, 4096] {
        let fixture = Fixture::new();
        let accepted = length == 4095;
        // An extended-length path of exactly `length` UTF-8 bytes: 195-byte
        // directories, then a file name of two-byte characters.
        let mut path =
            format!(r"\\?\{}", fixture.dir.to_str().unwrap().replace('/', r"\"));
        while length - path.len() > 220 {
            path.push('\\');
            path.push_str(&"d".repeat(195));
            fs::create_dir(&path).unwrap();
        }
        path.push('\\');
        while length - path.len() >= 2 {
            path.push('é');
        }
        if path.len() < length {
            path.push('x');
        }
        assert_eq!(path.len(), length);
        let path = Path::new(&path);

        let original = format!("keep\n{BEGIN}\nold\n{END}\n");
        let updated = format!("keep\n{BEGIN}\nnew\n{END}\n");
        fs::write(path, &original).unwrap();
        assert_eq!(block_status(path, block()).is_ok(), accepted);
        assert_eq!(upsert_block(path, b"new\n").is_ok(), accepted);
        let after = if accepted { &updated } else { &original };
        assert_eq!(fs::read(path).unwrap(), after.as_bytes());

        fs::write(path, "owned\n").unwrap();
        let removed = remove_document(path, b"owned\n", &[]);
        assert_eq!(removed.is_ok(), accepted);
        assert_eq!(path.exists(), !accepted);
    }
}

// A path byte that is not UTF-8 is marked in text and comes back as the
// byte, so the path differs from one named with a literal U+FFFD.
#[cfg(unix)]
#[test]
fn a_shown_path_keeps_bytes_that_are_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let odd = Path::new(std::ffi::OsStr::from_bytes(b"/h/cod\xffx"));
    let text = shown(odd).to_string();
    assert_eq!(text, "/h/cod\0ffx");
    assert_eq!(&*marked_bytes(&text), b"/h/cod\xffx");

    let literal = shown("/h/cod\u{fffd}x").to_string();
    assert_eq!(literal, "/h/cod\u{fffd}x");
    assert_eq!(&*marked_bytes(&literal), literal.as_bytes());

    // A NUL that is no mark stays as it is.
    assert_eq!(&*marked_bytes("a\0zz"), b"a\0zz");
    assert_eq!(&*marked_bytes("tail\0f"), b"tail\0f");
    // A mark is two hex digits: a sign is not one.
    assert_eq!(&*marked_bytes("a\0+fz"), b"a\0+fz");
    assert_eq!(&*marked_bytes("a\0-1z"), b"a\0-1z");
    assert_eq!(&*marked_bytes("a\0Ffz"), b"a\xffz");
}

// The byte budget counts path bytes, so a cut never falls inside a mark
// and a path of many such bytes keeps as much of its name as any other.
#[cfg(unix)]
#[test]
fn a_cut_shown_path_never_ends_inside_a_mark() {
    use std::os::unix::ffi::OsStrExt;
    let odd = Path::new(std::ffi::OsStr::from_bytes(b"/h/\xff\xff\xffend"));
    for (max, bytes) in [
        (3, &b"/h/"[..]),
        (4, b"/h/\xff"),
        (5, b"/h/\xff\xff"),
        (7, b"/h/\xff\xff\xffe"),
        (99, b"/h/\xff\xff\xffend"),
    ] {
        let text = shown_within(odd, max);
        assert_eq!(&*marked_bytes(&text), bytes, "{max}");
        assert_eq!(text.len(), bytes.len() + 2 * (bytes.len() - 3).min(3));
    }
    // A cut inside a character marks the bytes it keeps.
    let wide = Path::new(std::ffi::OsStr::from_bytes(b"/\xff/\xc3\xa9"));
    assert_eq!(shown_within(wide, 4), "/\0ff/\0c3");
}
