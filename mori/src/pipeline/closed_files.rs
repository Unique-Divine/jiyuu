//! Keep what the index has of a file that Mori may not read any more.
//!
//! A full build starts from nothing, so it has no rows of such a file. They
//! come from the index that the build replaces.

use crate::delta_rows::Text;
use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Connection, OptionalExtension, Result, ToSql, params};

/// No file has this digest. The build linked the other files without this one,
/// so the run that can read it again builds in full. It is
/// `CBM_FILE_HASH_TAKEN_OVER` in `store.h`.
pub(crate) const TAKEN_OVER: &str =
    "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

/// Other rows of the file.
const BY_FILE: [(&str, &str); 4] = [
    // The scan of this run says why a file is not indexed.
    (
        "SELECT project, rel_path, kind, detail FROM index_coverage
         WHERE project = ?1 AND rel_path = ?2
           AND kind NOT LIKE 'not\\_indexed%' ESCAPE '\\'",
        "INSERT OR IGNORE INTO index_coverage (project, rel_path, kind, detail)
         VALUES (?1, ?2, ?3, ?4)",
    ),
    (
        "SELECT project, rel_path, surface_sha, defs_json, ref_bloom, config_ctx
         FROM lsp_surface WHERE project = ?1 AND rel_path = ?2",
        "INSERT OR IGNORE INTO lsp_surface
         (project, rel_path, surface_sha, defs_json, ref_bloom, config_ctx)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    ),
    (
        "SELECT project, rel_path, line, syntax, raw, reason
         FROM doc_link_unresolved WHERE project = ?1 AND rel_path = ?2",
        "INSERT INTO doc_link_unresolved
         (project, rel_path, line, syntax, raw, reason)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    ),
    (
        "SELECT c.project, c.section_qn, c.target_qn, c.rank, c.score, c.p,
                c.evidence
         FROM doc_link_candidates c
         JOIN nodes n ON n.project = c.project
                     AND n.qualified_name = c.section_qn
         WHERE c.project = ?1 AND n.file_path = ?2",
        "INSERT INTO doc_link_candidates
         (project, section_qn, target_qn, rank, score, p, evidence)
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7
         WHERE EXISTS (SELECT 1 FROM nodes
                       WHERE project = ?1 AND qualified_name = ?3)",
    ),
];

/// The nodes of the file, its folders, and what it links to that belongs to no
/// file, such as a route. The build has the last two only if another file
/// needs them. With `OR` in place of `UNION`, SQLite reads every node of the
/// project for each file.
const NODES: &str = "
    WITH own AS (
        SELECT id FROM nodes WHERE project = ?1 AND file_path = ?2
    ), linked AS (
        SELECT target_id AS id FROM edges WHERE source_id IN own
        UNION SELECT source_id FROM edges WHERE target_id IN own
    )
    SELECT project, label, name, qualified_name, file_path, start_line,
           end_line, properties
    FROM nodes
    WHERE id IN (
        SELECT id FROM own
        UNION SELECT id FROM nodes
        WHERE project = ?1 AND label = 'Folder'
            AND substr(?2, 1, length(file_path) + 1) = file_path || '/'
        UNION SELECT n.id FROM linked JOIN nodes n ON n.id = linked.id
        WHERE NOT EXISTS (
            SELECT 1 FROM file_hashes h
            WHERE h.project = ?1 AND h.rel_path = n.file_path))";

/// The links of the file and of its folders, by the names of their ends.
const EDGES: &str = "
    WITH own AS (
        SELECT id FROM nodes WHERE project = ?1 AND file_path = ?2
    ), folders AS (
        SELECT id FROM nodes WHERE project = ?1 AND label = 'Folder'
            AND substr(?2, 1, length(file_path) + 1) = file_path || '/'
    )
    SELECT e.project, s.qualified_name, t.qualified_name, e.type,
           e.properties, s.file_path, h.sha256
    FROM edges e
    JOIN nodes s ON s.id = e.source_id
    JOIN nodes t ON t.id = e.target_id
    LEFT JOIN file_hashes h
        ON h.project = e.project AND h.rel_path = s.file_path
    WHERE e.id IN (
        SELECT id FROM edges WHERE source_id IN own
        UNION SELECT id FROM edges WHERE target_id IN own
        UNION SELECT id FROM edges WHERE target_id IN folders)";

/// The ends of a link in the new index. A link that starts in another file
/// counts only if that file is the same.
const ENDS: &str = "
    SELECT s.id, t.id
    FROM nodes s
    JOIN nodes t ON t.project = ?1 AND t.qualified_name = ?3
    WHERE s.project = ?1 AND s.qualified_name = ?2
      AND (?5 IS NULL OR EXISTS (
          SELECT 1 FROM file_hashes
          WHERE project = ?1 AND rel_path = ?4 AND sha256 IN (?5, ?6)))";

struct Column<'a>(ValueRef<'a>);

impl ToSql for Column<'_> {
    fn to_sql(&self) -> Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(self.0))
    }
}

/// Insert what `select` finds for the file in `old`, column by column. `extra`
/// follows the columns.
fn copy(
    old: &Connection,
    new: &Connection,
    [select, insert]: [&str; 2],
    file: [&[u8]; 2],
    extra: &[&str],
) -> Result<()> {
    let mut select = old.prepare_cached(select)?;
    let mut insert = new.prepare_cached(insert)?;
    let count = select.column_count();
    let mut rows = select.query(file.map(Text))?;
    while let Some(row) = rows.next()? {
        for at in 0..count {
            insert.raw_bind_parameter(at + 1, Column(row.get_ref(at)?))?;
        }
        for (at, text) in extra.iter().enumerate() {
            insert.raw_bind_parameter(count + at + 1, text)?;
        }
        insert.raw_execute()?;
    }
    Ok(())
}

/// Insert the links of the file in `old`. One statement that finds the ends and
/// inserts takes ten times as long. It could insert many rows, so SQLite first
/// copies each page that it changes, and a page has 64 KB.
fn copy_links(
    old: &Connection,
    new: &Connection,
    file: [&[u8]; 2],
) -> Result<()> {
    let mut select = old.prepare_cached(EDGES)?;
    let mut ends = new.prepare_cached(ENDS)?;
    let mut insert = new.prepare_cached(
        "INSERT OR IGNORE INTO edges
         (project, source_id, target_id, type, properties)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    let mut rows = select.query(file.map(Text))?;
    while let Some(row) = rows.next()? {
        let column = |at| row.get_ref(at).map(Column);
        let (project, kind, properties) = (column(0)?, column(3)?, column(4)?);
        let found = ends
            .query_row(
                params![
                    project,
                    column(1)?,
                    column(2)?,
                    column(5)?,
                    column(6)?,
                    TAKEN_OVER
                ],
                |ids| Ok((ids.get::<_, i64>(0)?, ids.get::<_, i64>(1)?)),
            )
            .optional()?;
        if let Some((source, target)) = found {
            insert
                .execute(params![project, source, target, kind, properties])?;
        }
    }
    Ok(())
}

/// The files of `old` at `path` or below it.
const FILES: &str = "
    SELECT rel_path FROM file_hashes
    WHERE project = ?1 AND (
        rel_path = ?2
        OR substr(rel_path, 1, length(?2) + 1) = ?2 || '/')";

/// Add the rows of `paths`, which are files or folders, in `old` to `new`, a
/// complete build without them. Returns how many files that were.
pub(crate) fn keep(
    old: &Connection,
    new: &Connection,
    project: &[u8],
    paths: &[&[u8]],
) -> Result<usize> {
    let change = new.unchecked_transaction()?;
    let mut known: Vec<Vec<u8>> = Vec::new();
    let mut files = old.prepare(FILES)?;
    for &path in paths {
        let rows = files.query_map([project, path].map(Text), |row| {
            Ok(row.get_ref(0)?.as_bytes()?.to_vec())
        })?;
        known.extend(rows.collect::<Result<Vec<_>>>()?);
    }
    for path in &known {
        let file = [project, path];
        // The digest comes first, because links ask for it.
        copy(
            old,
            new,
            [
                "SELECT project, rel_path, mtime_ns, size FROM file_hashes
                 WHERE project = ?1 AND rel_path = ?2",
                "INSERT OR REPLACE INTO file_hashes
                 (project, rel_path, mtime_ns, size, sha256)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            ],
            file,
            &[TAKEN_OVER],
        )?;
        copy(
            old,
            new,
            [
                NODES,
                "INSERT OR IGNORE INTO nodes
                 (project, label, name, qualified_name, file_path, start_line,
                  end_line, properties)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            ],
            file,
            &[],
        )?;
        copy(
            old,
            new,
            [
                "SELECT v.project, n.qualified_name, v.vector
                 FROM node_vectors v JOIN nodes n ON n.id = v.node_id
                 WHERE n.project = ?1 AND n.file_path = ?2",
                "INSERT OR IGNORE INTO node_vectors (project, node_id, vector)
                 SELECT ?1, id, ?3 FROM nodes
                 WHERE project = ?1 AND qualified_name = ?2",
            ],
            file,
            &[],
        )?;
    }
    // Two such files can link to each other, so all nodes come first.
    for path in &known {
        let file = [project, path];
        copy_links(old, new, file)?;
        for (select, insert) in BY_FILE {
            copy(old, new, [select, insert], file, &[])?;
        }
    }
    change.commit()?;
    Ok(known.len())
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use crate::delta_rows_ffi::{Store, bytes, connection, list};
    use std::ffi::{c_char, c_int};

    /// The number of files whose rows `new` got from `old`, or -1 with `new` as
    /// it was. An index of another `version` has nothing to give.
    ///
    /// # Safety
    /// Both stores are live, and the texts are terminated and live.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_keep_closed_files(
        old: Store,
        new: Store,
        project: *const c_char,
        paths: *const *const c_char,
        count: usize,
        version: c_int,
    ) -> c_int {
        // SAFETY: the caller upholds it.
        let (old, new, project, paths) = unsafe {
            (
                connection(old),
                connection(new),
                bytes(project),
                list(paths, count),
            )
        };
        let (Some(old), Some(new)) = (old, new) else {
            return -1;
        };
        super::is_version(&old, project, version)
            .and_then(|same| {
                if same {
                    super::keep(&old, &new, project, &paths)
                } else {
                    Ok(0)
                }
            })
            .map_or(-1, |files| files as c_int)
    }
}

/// The rows of another version can mean something else.
#[cfg(feature = "native-engine-abi")]
fn is_version(old: &Connection, project: &[u8], version: i32) -> Result<bool> {
    old.prepare_cached(
        "SELECT 1 FROM index_coverage_meta
         WHERE project = ?1 AND coverage_version = ?2",
    )?
    .exists(params![Text(project), version])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Files a.py and b.py call each other, and c.py calls a.py. Route r is
    /// only in a.py. Folder d has a.py.
    fn index(rows: &str) -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE file_hashes (project, rel_path, sha256, mtime_ns,
                size, PRIMARY KEY (project, rel_path));
            CREATE TABLE nodes (id INTEGER PRIMARY KEY, project, label, name,
                qualified_name, file_path, start_line, end_line, properties,
                UNIQUE (project, qualified_name));
            CREATE TABLE edges (id INTEGER PRIMARY KEY, project, source_id,
                target_id, type, properties, UNIQUE (source_id, target_id, type));
            CREATE TABLE node_vectors (node_id INTEGER PRIMARY KEY, project,
                vector);
            CREATE TABLE lsp_surface (project, rel_path, surface_sha,
                defs_json, ref_bloom, config_ctx, PRIMARY KEY (project, rel_path));
            CREATE TABLE index_coverage (project, rel_path, kind, detail,
                PRIMARY KEY (project, rel_path, kind));
            CREATE TABLE doc_link_candidates (project, section_qn, target_qn,
                rank, score, p, evidence);
            CREATE TABLE doc_link_unresolved (project, rel_path, line, syntax,
                raw, reason);",
        )
        .unwrap();
        db.execute_batch(rows).unwrap();
        db
    }

    fn node(id: i32, label: &str, name: &str, file: &str) -> String {
        format!(
            "INSERT INTO nodes VALUES ({id}, 'p', '{label}', '{name}',
                '{name}', '{file}', 1, 2, '{{}}');"
        )
    }

    fn edges(db: &Connection) -> Vec<String> {
        db.prepare(
            "SELECT s.name || ' ' || e.type || ' ' || t.name FROM edges e
             JOIN nodes s ON s.id = source_id JOIN nodes t ON t.id = target_id
             ORDER BY 1",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_>>()
        .unwrap()
    }

    #[test]
    fn a_closed_file_keeps_its_rows_and_its_links() {
        let old = index(
            &[
                "INSERT INTO file_hashes VALUES ('p', 'd/a.py', 'a1', 5, 6),
                    ('p', 'b.py', 'b1', 0, 0), ('p', 'c.py', 'c1', 0, 0);",
                &node(1, "Folder", "d", "d"),
                &node(2, "Function", "a", "d/a.py"),
                &node(3, "Function", "b", "b.py"),
                &node(4, "Function", "c", "c.py"),
                &node(5, "Route", "r", ""),
                &node(6, "Function", "gone", "gone.py"),
                "INSERT INTO edges VALUES (1, 'p', 1, 2, 'CONTAINS', '{}'),
                    (2, 'p', 2, 3, 'CALLS', '{}'), (3, 'p', 3, 2, 'CALLS', '{}'),
                    (4, 'p', 4, 2, 'CALLS', '{}'), (5, 'p', 2, 5, 'HANDLES', '{}'),
                    (6, 'p', 3, 4, 'CALLS', '{}');
                INSERT INTO node_vectors VALUES (2, 'p', x'0102');
                INSERT INTO lsp_surface VALUES ('p', 'd/a.py', 's', '[]', NULL, '');
                INSERT INTO index_coverage VALUES
                    ('p', 'd/a.py', 'parse_partial', '3-4'),
                    ('p', 'd/a.py', 'not_indexed_file', 'old reason');",
            ]
            .concat(),
        );
        // c.py changed, so its call is the business of the build.
        let new = index(
            &[
                "INSERT INTO file_hashes VALUES ('p', 'b.py', 'b1', 0, 0),
                    ('p', 'c.py', 'c2', 0, 0);",
                &node(1, "Function", "c", "c.py"),
                &node(2, "Function", "b", "b.py"),
            ]
            .concat(),
        );
        let paths: [&[u8]; 2] = [b"d/a.py", b"never/seen.py"];
        let folder: [&[u8]; 1] = [b"d"];
        for paths in [&paths[..], &folder] {
            assert_eq!(keep(&old, &new, b"p", paths).unwrap(), 1);
            assert_eq!(
                edges(&new),
                ["a CALLS b", "a HANDLES r", "b CALLS a", "d CONTAINS a"]
            );
        }
        let one = |sql: &str| -> String {
            new.query_row(sql, [], |row| row.get(0)).unwrap()
        };
        assert_eq!(
            one("SELECT sha256 || size FROM file_hashes
                 WHERE rel_path = 'd/a.py'"),
            format!("{TAKEN_OVER}6")
        );
        assert_eq!(
            one("SELECT name || hex(vector) FROM node_vectors
                 JOIN nodes ON id = node_id"),
            "a0102"
        );
        assert_eq!(one("SELECT rel_path FROM lsp_surface"), "d/a.py");
        assert_eq!(
            one("SELECT group_concat(kind || detail) FROM index_coverage"),
            "parse_partial3-4"
        );
    }

    #[test]
    fn two_closed_files_keep_the_links_between_them() {
        let old = index(
            &[
                "INSERT INTO file_hashes VALUES ('p', 'a.py', 'a1', 0, 0),
                    ('p', 'b.py', 'b1', 0, 0);",
                &node(1, "Function", "a", "a.py"),
                &node(2, "Function", "b", "b.py"),
                "INSERT INTO edges VALUES (1, 'p', 1, 2, 'CALLS', '{}'),
                    (2, 'p', 2, 1, 'CALLS', '{}');",
            ]
            .concat(),
        );
        let new = index("");
        assert_eq!(keep(&old, &new, b"p", &[b"a", b"b."]).unwrap(), 0);
        assert_eq!(keep(&old, &new, b"p", &[b"a.py", b"b.py"]).unwrap(), 2);
        assert_eq!(edges(&new), ["a CALLS b", "b CALLS a"]);
    }
}
