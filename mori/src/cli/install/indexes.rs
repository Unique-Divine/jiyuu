use std::fs;
use std::io::Write;
use std::path::Path;

fn is_index(name: &[u8]) -> bool {
    name.len() > 3
        && name.ends_with(b".db")
        && !name.ends_with(b".adr.db")
        && !matches!(name, b"_config.db" | b"_cross_repo.db")
}

pub(super) fn count(cache: Option<&Path>) -> usize {
    let Some(cache) = cache else { return 0 };
    let Ok(entries) = fs::read_dir(cache) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| is_index(entry.file_name().as_encoded_bytes()))
        .count()
}

pub(super) fn prepare_install(
    cache: Option<&Path>,
    reset: bool,
    dry_run: bool,
    out: &mut impl Write,
    ask: impl FnOnce(&str, &mut dyn Write) -> bool,
) -> (bool, bool) {
    let count = count(cache);
    if count == 0 {
        return (true, false);
    }
    if !reset {
        let _ = writeln!(
            out,
            "Found {count} existing index(es). Keeping them. After install, re-index to pick up this version's improvements:"
        );
        list(cache, out);
        let _ = writeln!(out);
        return (true, false);
    }
    let _ = writeln!(out, "Found {count} existing index(es):");
    list(cache, out);
    let _ = writeln!(out);
    if !ask("Delete these indexes and continue with install?", out) {
        let _ = writeln!(out, "Install cancelled.");
        return (false, false);
    }
    (true, !dry_run)
}

pub(super) fn decide_uninstall(
    cache: Option<&Path>,
    requested: bool,
    dry_run: bool,
    interactive: bool,
    out: &mut impl Write,
    ask: impl FnOnce(&str, &mut dyn Write) -> bool,
) -> bool {
    let count = count(cache);
    if count == 0 {
        return false;
    }
    let _ = writeln!(out, "\nFound {count} index(es):");
    list(cache, out);
    if !requested
        && !(interactive && ask("Delete these indexes? (default: no)", out))
    {
        let _ = write!(out, "Indexes kept in ");
        let path = cache.map_or(b"the cache directory".as_slice(), |path| {
            path.as_os_str().as_encoded_bytes()
        });
        let _ = out.write_all(path);
        let _ = writeln!(
            out,
            ". To remove them, uninstall with --delete-indexes or delete the project .db files there."
        );
        return false;
    }
    if dry_run {
        let _ = writeln!(out, "(dry-run — indexes would be deleted)");
        return false;
    }
    true
}

pub(super) fn list(cache: Option<&Path>, out: &mut impl Write) -> usize {
    let Some(cache) = cache else { return 0 };
    let Ok(entries) = fs::read_dir(cache) else {
        return 0;
    };
    let mut count = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if is_index(name.as_encoded_bytes()) {
            let _ = out.write_all(b"  ");
            let _ = out.write_all(cache.as_os_str().as_encoded_bytes());
            let _ = out.write_all(b"/");
            let _ = out.write_all(name.as_encoded_bytes());
            let _ = out.write_all(b"\n");
            count += 1;
        }
    }
    count
}

fn append(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    name.into()
}

fn remove_sidecars(path: &Path) {
    for suffix in ["-wal", "-shm", "-journal"] {
        let _ = fs::remove_file(append(path, suffix));
    }
}

pub(super) fn remove(cache: Option<&Path>) -> usize {
    let Some(cache) = cache else { return 0 };
    let Ok(entries) = fs::read_dir(cache) else {
        return 0;
    };
    let mut count = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let bytes = name.as_encoded_bytes();
        let path = entry.path();
        if is_index(bytes) {
            let staged = append(&path, ".tmp");
            let _ = fs::remove_file(&staged);
            if fs::remove_file(&path).is_ok() {
                count += 1;
            }
            remove_sidecars(&path);
            remove_sidecars(&staged);
            let _ = fs::remove_file(append(&path, ".shared"));
        } else if bytes.ends_with(b".adr.db") {
            let _ = fs::remove_file(&path);
            remove_sidecars(&path);
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_cache(names: &[&str], test: impl FnOnce(&Path)) {
        let path = std::env::temp_dir().join(format!(
            "mori-indexes-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&path).unwrap();
        for name in names {
            fs::write(path.join(name), "db").unwrap();
        }
        test(&path);
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn cli_remove_indexes_deletes_orphan_sqlite_sidecars_issue2054() {
        with_cache(&["proj.db", "proj.db-wal", "proj.db-shm"], |cache| {
            assert_eq!(remove(Some(cache)), 1);
            assert_eq!(fs::read_dir(cache).unwrap().count(), 0);
        });
    }

    #[test]
    fn cli_index_enumeration_skips_internal_cache_dbs() {
        with_cache(
            &["_config.db", "_cross_repo.db", "proj.db", "_work-api.db"],
            |cache| {
                let mut output = Vec::new();
                assert_eq!(list(Some(cache), &mut output), 2);
                assert_eq!(remove(Some(cache)), 2);
                assert_eq!(fs::read_dir(cache).unwrap().count(), 2);
                assert_eq!(fs::read(cache.join("_config.db")).unwrap(), b"db");
                assert_eq!(
                    fs::read(cache.join("_cross_repo.db")).unwrap(),
                    b"db"
                );
            },
        );
    }

    #[test]
    fn removes_staged_and_adr_sidecars() {
        with_cache(
            &[
                "proj.db",
                "proj.db.tmp",
                "proj.db.tmp-journal",
                "proj.db.adr.db",
                "proj.db.adr.db-wal",
                "proj.db.shared",
                "orphan.adr.db",
            ],
            |cache| {
                assert_eq!(list(Some(cache), &mut Vec::new()), 1);
                assert_eq!(remove(Some(cache)), 1);
                assert_eq!(fs::read_dir(cache).unwrap().count(), 0);
            },
        );
    }

    // C: repro_issue607_reset_indexes_deletes. `install --reset-indexes`
    // with the prompt answered yes is the one path that deletes an index.
    #[test]
    fn reset_with_an_affirmative_answer_deletes_the_index_issue607() {
        use crate::install::prompt::Prompt;

        with_cache(&["proj.db", "proj.db-wal"], |cache| {
            let prompt = Prompt { answer: Some(true) };
            let mut out = Vec::new();
            let decision = prepare_install(
                Some(cache),
                true,
                false,
                &mut out,
                |question, mut out| {
                    let mut err = Vec::new();
                    prompt.ask(
                        question,
                        false,
                        &mut &b""[..],
                        &mut out,
                        &mut err,
                    )
                },
            );
            assert_eq!(decision, (true, true));
            let out = String::from_utf8(out).unwrap();
            assert!(out.contains(
                "Delete these indexes and continue with install? (y/n): y (auto)"
            ));
            assert_eq!(count(Some(cache)), 1);
            assert_eq!(remove(Some(cache)), 1);
            assert_eq!(fs::read_dir(cache).unwrap().count(), 0);
        });
    }

    #[test]
    fn index_deletion_requires_explicit_consent_and_live_run() {
        with_cache(&["proj.db"], |cache| {
            let mut out = Vec::new();
            assert_eq!(
                prepare_install(
                    Some(cache),
                    false,
                    false,
                    &mut out,
                    |_, _| panic!("unexpected prompt")
                ),
                (true, false)
            );
            assert_eq!(
                prepare_install(Some(cache), true, false, &mut out, |_, _| {
                    false
                }),
                (false, false)
            );
            assert_eq!(
                prepare_install(Some(cache), true, true, &mut out, |_, _| true),
                (true, false)
            );
            assert!(!decide_uninstall(
                Some(cache),
                false,
                false,
                false,
                &mut out,
                |_, _| panic!("unexpected prompt")
            ));
            assert!(decide_uninstall(
                Some(cache),
                true,
                false,
                false,
                &mut out,
                |_, _| panic!("unexpected prompt")
            ));
            assert!(!decide_uninstall(
                Some(cache),
                true,
                true,
                true,
                &mut out,
                |_, _| panic!("unexpected prompt")
            ));
            assert!(decide_uninstall(
                Some(cache),
                false,
                false,
                true,
                &mut out,
                |_, _| true
            ));
            assert_eq!(count(Some(cache)), 1);
        });
    }
}
