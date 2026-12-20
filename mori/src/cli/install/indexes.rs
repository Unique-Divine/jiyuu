use std::fs;
use std::io::Write;
use std::path::Path;

fn is_index(name: &[u8]) -> bool {
    name.len() > 3
        && name.ends_with(b".db")
        && !name.ends_with(b".adr.db")
        && !matches!(name, b"_config.db" | b"_cross_repo.db")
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
                "orphan.adr.db",
            ],
            |cache| {
                assert_eq!(list(Some(cache), &mut Vec::new()), 1);
                assert_eq!(remove(Some(cache)), 1);
                assert_eq!(fs::read_dir(cache).unwrap().count(), 0);
            },
        );
    }
}
