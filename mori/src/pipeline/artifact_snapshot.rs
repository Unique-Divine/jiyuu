//! The copy of an index that an export compresses.

use rusqlite::{
    Connection, OpenFlags, Result,
    types::{ToSqlOutput, ValueRef},
};
use std::path::Path;

/// The indexes that an import builds again.
const REBUILT: [&str; 9] = [
    "idx_nodes_label",
    "idx_nodes_name",
    "idx_nodes_file",
    "idx_edges_source",
    "idx_edges_target",
    "idx_edges_type",
    "idx_edges_target_type",
    "idx_edges_source_type",
    "idx_edges_url_path",
];

/// The project's decision record, which is stored beside the index.
pub(crate) struct Adr<'a> {
    project: &'a [u8],
    content: &'a [u8],
    created_at: &'a [u8],
    updated_at: &'a [u8],
}

#[derive(Debug, PartialEq)]
enum Failure {
    Open(String),
    Copy(String),
}

/// A text parameter. Paths and records are bytes, not always UTF-8.
fn text(bytes: &[u8]) -> ToSqlOutput<'_> {
    ToSqlOutput::Borrowed(ValueRef::Text(bytes))
}

fn open(path: &Path) -> Result<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
}

/// Copy the index at `source` to `copy`, which must not exist yet.
fn snapshot(
    source: &Path,
    copy: &Path,
    strip: bool,
    adr: Option<&Adr<'_>>,
) -> std::result::Result<(), Failure> {
    let source =
        open(source).map_err(|error| Failure::Open(error.to_string()))?;
    let target = copy.as_os_str().as_encoded_bytes();
    // The bytes of the main file alone can miss what is still in the WAL, or
    // be torn by a checkpoint. VACUUM INTO is one consistent state.
    source
        .execute("VACUUM INTO ?1", [text(target)])
        .map_err(|error| Failure::Copy(error.to_string()))?;
    drop(source);
    // A larger copy, or one without the record, is still a good export.
    if strip {
        let _ = strip_indexes(copy);
    }
    let _ = replace_adr(copy, adr);
    Ok(())
}

fn strip_indexes(copy: &Path) -> Result<()> {
    let db = open(copy)?;
    for index in REBUILT {
        db.execute_batch(&format!("DROP INDEX IF EXISTS {index}"))?;
    }
    db.execute_batch("VACUUM")
}

/// Leave exactly the current record in the copy. An index can still hold one
/// from before records moved out of it, and a deleted record must not come
/// back through an import.
fn replace_adr(copy: &Path, adr: Option<&Adr<'_>>) -> Result<()> {
    let db = open(copy)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS project_summaries (\
         project TEXT PRIMARY KEY, summary TEXT NOT NULL, \
         source_hash TEXT NOT NULL, created_at TEXT NOT NULL, \
         updated_at TEXT NOT NULL); \
         DELETE FROM project_summaries",
    )?;
    if let Some(adr) = adr {
        db.execute(
            "INSERT INTO project_summaries \
             (project, summary, source_hash, created_at, updated_at) \
             VALUES (?1, ?2, '', ?3, ?4)",
            [
                text(adr.project),
                text(adr.content),
                text(adr.created_at),
                text(adr.updated_at),
            ],
        )?;
    }
    Ok(())
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::{Adr, Failure};
    use crate::compile_commands::malloc_string;
    use crate::settings::ffi::path;
    use std::ffi::{CStr, c_char, c_int};

    #[repr(C)]
    struct CAdr {
        project: *const c_char,
        content: *const c_char,
        created_at: *const c_char,
        updated_at: *const c_char,
    }

    /// Returns 0, 1 if the index cannot be opened, or 2 if it cannot be
    /// copied. C frees `*error`, which is set on a failure.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_artifact_snapshot(
        source: *const c_char,
        copy: *const c_char,
        strip: bool,
        adr: *const CAdr,
        error: *mut *mut c_char,
    ) -> c_int {
        // SAFETY: C lends terminated strings and the record for this call, and
        // `error` is writable. Only the paths are never NULL.
        let result = unsafe {
            let bytes = |text: *const c_char| {
                (!text.is_null()).then(|| CStr::from_ptr(text).to_bytes())
            };
            let adr = adr.as_ref().and_then(|adr| {
                Some(Adr {
                    project: bytes(adr.project)?,
                    content: bytes(adr.content)?,
                    created_at: bytes(adr.created_at).unwrap_or_default(),
                    updated_at: bytes(adr.updated_at).unwrap_or_default(),
                })
            });
            let paths =
                path(CStr::from_ptr(source)).zip(path(CStr::from_ptr(copy)));
            match paths {
                Some((source, copy)) => {
                    super::snapshot(source, copy, strip, adr.as_ref())
                }
                None => Err(Failure::Open("invalid path".to_owned())),
            }
        };
        let (code, text) = match result {
            Ok(()) => return 0,
            Err(Failure::Open(text)) => (1, text),
            Err(Failure::Copy(text)) => (2, text),
        };
        // SAFETY: `error` is writable, as above.
        unsafe { error.write(malloc_string(text.as_bytes())) };
        code
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("mori-snapshot-{name}-{}", std::process::id());
            let folder = std::env::temp_dir().join(name);
            std::fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn count(db: &Connection, sql: &str) -> i64 {
        db.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    const INDEXES: &str =
        "SELECT count(*) FROM sqlite_master WHERE name LIKE 'idx_%'";

    #[test]
    fn a_copy_has_the_wal_and_only_the_current_record() {
        let folder = Folder::new("copy");
        let live = folder.0.join("it's.db");
        let db = Connection::open(&live).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
            CREATE TABLE nodes (label TEXT, name TEXT);
            CREATE INDEX idx_nodes_label ON nodes(label);
            CREATE INDEX idx_other ON nodes(name);
            CREATE TABLE project_summaries (project TEXT PRIMARY KEY,
                summary TEXT NOT NULL, source_hash TEXT NOT NULL,
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
            INSERT INTO project_summaries VALUES ('p', 'deleted', '', '', '');
            INSERT INTO nodes VALUES ('File', 'a');",
        )
        .unwrap();
        let adr = Adr {
            project: b"p",
            content: b"current",
            created_at: b"1",
            updated_at: b"",
        };
        for (strip, adr, indexes) in [(false, None, 2), (true, Some(&adr), 1)] {
            let copy = folder.0.join(format!("it's {strip}.db"));
            snapshot(&live, &copy, strip, adr).unwrap();
            let copied = Connection::open(&copy).unwrap();
            assert_eq!(count(&copied, "SELECT count(*) FROM nodes"), 1);
            assert_eq!(count(&copied, INDEXES), indexes);
            let records = "SELECT count(*) FROM project_summaries";
            assert_eq!(count(&copied, records), i64::from(adr.is_some()));
            let current = "SELECT count(*) FROM project_summaries \
                WHERE summary = 'current' AND created_at = '1'";
            assert_eq!(count(&copied, current), i64::from(adr.is_some()));
        }
        // The live index keeps its own indexes and its old record.
        assert_eq!(count(&db, INDEXES), 2);
    }

    #[test]
    fn a_failure_tells_the_index_from_the_copy() {
        let folder = Folder::new("failure");
        let live = folder.0.join("live.db");
        let copy = folder.0.join("copy.db");
        let missing = snapshot(&live, &copy, false, None);
        assert!(matches!(missing, Err(Failure::Open(_))));
        assert!(!live.exists() && !copy.exists());

        let db = Connection::open(&live).unwrap();
        db.execute_batch("CREATE TABLE nodes (name TEXT)").unwrap();
        std::fs::write(&copy, "taken").unwrap();
        let taken = snapshot(&live, &copy, false, None);
        assert!(matches!(taken, Err(Failure::Copy(_))));
        assert_eq!(std::fs::read(&copy).unwrap(), b"taken");
    }
}
