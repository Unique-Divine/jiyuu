//! Take the rows of changed files out of a staged index before it is patched.

use rusqlite::{
    Connection, Error, Result, ToSql, params_from_iter,
    types::{ToSqlOutput, ValueRef},
};
use std::collections::HashSet;

/// Paths bound to one statement.
pub(crate) const CHUNK: usize = 200;

/// A text parameter. Paths and names are bytes, not always UTF-8.
pub(crate) struct Text<'a>(pub(crate) &'a [u8]);

impl ToSql for Text<'_> {
    fn to_sql(&self) -> Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(ValueRef::Text(self.0)))
    }
}

/// An edge kept by the names of its ends, because their ids will change.
#[derive(Debug, PartialEq)]
pub(crate) struct SavedEdge {
    pub(crate) source: Vec<u8>,
    pub(crate) target: Vec<u8>,
    pub(crate) kind: Vec<u8>,
    pub(crate) props: Vec<u8>,
}

/// `?2,?3,...` for the paths of one chunk. `?1` is the project.
pub(crate) fn placeholders(count: usize) -> String {
    let names: Vec<_> = (2..count + 2).map(|i| format!("?{i}")).collect();
    names.join(",")
}

pub(crate) fn bind<'a>(
    project: &'a [u8],
    rest: &[&'a [u8]],
) -> impl Iterator<Item = Text<'a>> {
    std::iter::once(project)
        .chain(rest.iter().copied())
        .map(Text)
}

/// Whether every run computes this edge again. An old copy could be an edge
/// that a full build would not make.
fn recomputed(kind: &[u8], props: &[u8]) -> bool {
    const ENV_READ: &[u8] = br#""strategy":"env_read""#;
    match kind {
        b"SIMILAR_TO"
        | b"SEMANTICALLY_RELATED"
        | b"FILE_CHANGES_WITH"
        | b"DATA_FLOWS" => true,
        // The env join makes these from variables that a file owns.
        b"CONFIGURES" => {
            props.windows(ENV_READ.len()).any(|part| part == ENV_READ)
        }
        _ => false,
    }
}

/// Save the edges that lead from other files into `paths`.
pub(crate) fn snapshot_inbound(
    db: &Connection,
    project: &[u8],
    paths: &[&[u8]],
) -> Result<Vec<SavedEdge>> {
    // The query leaves out the sources of its own chunk only. A source in
    // another chunk is read again too, so its old edge must not come back.
    let purged: HashSet<&[u8]> = paths.iter().copied().collect();
    let mut saved = Vec::new();
    for chunk in paths.chunks(CHUNK) {
        let list = placeholders(chunk.len());
        // CROSS JOIN makes SQLite start at the nodes. Otherwise it walks every
        // edge of the project: 14.6 s against 4 ms at the size of a kernel.
        let mut query = db.prepare(&format!(
            "SELECT src.qualified_name, tgt.qualified_name, e.type, \
             e.properties, src.file_path \
             FROM nodes tgt \
             CROSS JOIN edges e ON e.target_id = tgt.id \
             CROSS JOIN nodes src ON e.source_id = src.id \
             WHERE tgt.project = ?1 AND tgt.file_path IN ({list}) \
             AND src.file_path NOT IN ({list}) \
             AND src.file_path <> '' AND src.file_path IS NOT NULL"
        ))?;
        let mut rows = query.query(params_from_iter(bind(project, chunk)))?;
        while let Some(row) = rows.next()? {
            let text = |i| -> Result<Option<&[u8]>> {
                Ok(row.get_ref(i)?.as_bytes_or_null()?)
            };
            let kind = text(2)?.unwrap_or_default();
            let props = text(3)?;
            if recomputed(kind, props.unwrap_or_default())
                || text(4)?.is_some_and(|source| purged.contains(source))
            {
                continue;
            }
            saved.push(SavedEdge {
                source: text(0)?.unwrap_or_default().to_vec(),
                target: text(1)?.unwrap_or_default().to_vec(),
                kind: kind.to_vec(),
                props: props.unwrap_or(b"{}").to_vec(),
            });
        }
    }
    Ok(saved)
}

/// Delete the nodes of `paths`, and report the files done about 20 times.
pub(crate) fn purge(
    db: &Connection,
    project: &[u8],
    paths: &[&[u8]],
    mut progress: impl FnMut(usize),
) -> Result<()> {
    const REPORTS: usize = 20;
    let stride = paths.len().div_ceil(CHUNK).div_ceil(REPORTS);
    let mut done = 0;
    for (i, chunk) in paths.chunks(CHUNK).enumerate() {
        db.prepare(&format!(
            "DELETE FROM nodes WHERE project = ?1 AND file_path IN ({})",
            placeholders(chunk.len())
        ))?
        .execute(params_from_iter(bind(project, chunk)))?;
        done += chunk.len();
        if (i + 1) % stride == 0 || done == paths.len() {
            progress(done);
        }
    }
    Ok(())
}

/// Delete the `label` nodes that have no file and no edge, and count them.
pub(crate) fn drop_edgeless(
    db: &Connection,
    project: &[u8],
    label: &[u8],
) -> Result<usize> {
    // An (id, type) index serves each NOT EXISTS.
    db.execute(
        "DELETE FROM nodes WHERE project = ?1 AND label = ?2 \
         AND (file_path IS NULL OR file_path = '') \
         AND NOT EXISTS (SELECT 1 FROM edges e WHERE e.target_id = nodes.id) \
         AND NOT EXISTS (SELECT 1 FROM edges e WHERE e.source_id = nodes.id)",
        params_from_iter(bind(project, &[label])),
    )
}

/// Delete the `label` nodes that no edge of `kinds` touches, and count them.
/// Without a kind every node would go, so that is an error.
pub(crate) fn drop_unreferenced(
    db: &Connection,
    project: &[u8],
    label: &[u8],
    kinds: &[&[u8]],
) -> Result<usize> {
    if kinds.is_empty() {
        return Err(Error::InvalidQuery);
    }
    let mut sql =
        "DELETE FROM nodes WHERE project = ?1 AND label = ?2".to_owned();
    for kind in 3..kinds.len() + 3 {
        for end in ["target_id", "source_id"] {
            sql += &format!(
                " AND NOT EXISTS (SELECT 1 FROM edges e WHERE e.project = ?1 \
                 AND e.{end} = nodes.id AND e.type = ?{kind})"
            );
        }
    }
    let texts: Vec<_> = std::iter::once(label)
        .chain(kinds.iter().copied())
        .collect();
    db.execute(&sql, params_from_iter(bind(project, &texts)))
}

/// Delete the `kind` edges that start at a `label` node, and count them.
pub(crate) fn drop_edges_from_label(
    db: &Connection,
    project: &[u8],
    kind: &[u8],
    label: &[u8],
) -> Result<usize> {
    db.execute(
        "DELETE FROM edges WHERE project = ?1 AND type = ?2 AND source_id IN \
         (SELECT id FROM nodes WHERE project = ?1 AND label = ?3)",
        params_from_iter(bind(project, &[kind, label])),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nodes 1 to 3 are in a.py, b.py and c.py. Node 4 has no file.
    fn graph() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            r#"PRAGMA foreign_keys = ON;
            CREATE TABLE nodes (id INTEGER PRIMARY KEY, project TEXT,
                label TEXT, qualified_name TEXT, file_path TEXT);
            CREATE TABLE edges (
                source_id INTEGER REFERENCES nodes(id) ON DELETE CASCADE,
                target_id INTEGER REFERENCES nodes(id) ON DELETE CASCADE,
                project TEXT, type TEXT, properties TEXT);
            INSERT INTO nodes VALUES (1, 'p', 'Function', 'a', 'a.py'),
                (2, 'p', 'Function', 'b', 'b.py'),
                (3, 'p', 'Function', 'c', 'c.py'),
                (4, 'p', 'Route', 'r', ''), (5, 'q', 'Route', 'other', '');"#,
        )
        .unwrap();
        db
    }

    fn edge(db: &Connection, ends: (i64, i64), kind: &str, props: Option<&str>) {
        db.execute(
            "INSERT INTO edges VALUES (?1, ?2, 'p', ?3, ?4)",
            (ends.0, ends.1, kind, props),
        )
        .unwrap();
    }

    fn names(db: &Connection) -> String {
        db.query_row(
            "SELECT group_concat(qualified_name, '') FROM \
             (SELECT qualified_name FROM nodes ORDER BY id)",
            [],
            |row| row.get(0),
        )
        .unwrap()
    }

    /// `path`, preceded by enough other paths to put it into a later chunk.
    fn later<'a>(first: &'a [u8], path: &'a [u8]) -> Vec<&'a [u8]> {
        let mut paths = vec![first];
        paths.resize(CHUNK, b"missing.py");
        paths.push(path);
        paths
    }

    #[test]
    fn only_edges_from_unchanged_files_are_saved() {
        let db = graph();
        edge(&db, (1, 2), "CALLS", None);
        edge(&db, (1, 2), "CONFIGURES", Some(r#"{"strategy":"key"}"#));
        edge(
            &db,
            (1, 2),
            "CONFIGURES",
            Some(r#"{"strategy":"env_read"}"#),
        );
        for kind in [
            "SIMILAR_TO",
            "SEMANTICALLY_RELATED",
            "FILE_CHANGES_WITH",
            "DATA_FLOWS",
        ] {
            edge(&db, (1, 2), kind, Some("{}"));
        }
        edge(&db, (4, 2), "HANDLES", Some("{}"));
        edge(&db, (2, 1), "CALLS", Some("{}"));
        edge(&db, (3, 2), "CALLS", Some("{}"));

        let saved = |source: &str, kind: &str, props: &str| SavedEdge {
            source: source.into(),
            target: b"b".into(),
            kind: kind.into(),
            props: props.into(),
        };
        let a = [
            saved("a", "CALLS", "{}"),
            saved("a", "CONFIGURES", r#"{"strategy":"key"}"#),
        ];
        let found = snapshot_inbound(&db, b"p", &[b"b.py", b"c.py"]).unwrap();
        assert_eq!(found, a);
        // c.py is read again as well, although another query handles it.
        let far = snapshot_inbound(&db, b"p", &later(b"b.py", b"c.py"));
        assert_eq!(far.unwrap(), a);
        assert_eq!(snapshot_inbound(&db, b"q", &[b"b.py"]).unwrap(), []);
    }

    #[test]
    fn purging_reaches_every_chunk_and_reports_about_twenty_times() {
        let db = graph();
        edge(&db, (1, 2), "CALLS", None);
        let mut reports = Vec::new();
        purge(&db, b"p", &later(b"a.py", b"c.py"), |n| reports.push(n)).unwrap();
        assert_eq!(names(&db), "brother");
        assert_eq!(reports, [200, 201]);

        let many = vec![b"missing.py".as_slice(); 4201];
        reports.clear();
        purge(&db, b"p", &many, |n| reports.push(n)).unwrap();
        assert_eq!(reports.len(), 11);
        assert_eq!((reports[0], reports[10]), (400, 4201));
    }

    #[test]
    fn a_node_without_edges_goes_only_if_no_file_owns_it() {
        let db = graph();
        edge(&db, (1, 4), "CALLS", None);
        assert_eq!(drop_edgeless(&db, b"p", b"Route").unwrap(), 0);
        db.execute_batch("DELETE FROM edges").unwrap();
        assert_eq!(drop_edgeless(&db, b"p", b"Function").unwrap(), 0);
        assert_eq!(drop_edgeless(&db, b"p", b"Route").unwrap(), 1);
        assert_eq!(names(&db), "abcother");
    }

    #[test]
    fn an_edge_of_a_listed_kind_keeps_either_end() {
        let db = graph();
        edge(&db, (1, 2), "SPAWNS", None);
        edge(&db, (3, 4), "CALLS", None);
        let kinds: [&[u8]; 2] = [b"SPAWNS", b"RUNS"];
        let drop = |kinds| drop_unreferenced(&db, b"p", b"Function", kinds);
        assert!(drop(&[]).is_err());
        assert_eq!(drop(&kinds).unwrap(), 1);
        assert_eq!(names(&db), "abrother");
    }

    #[test]
    fn edges_go_by_their_kind_and_the_label_of_their_source() {
        let db = graph();
        edge(&db, (1, 4), "CONFIGURES", None);
        edge(&db, (4, 1), "CONFIGURES", None);
        edge(&db, (4, 2), "CALLS", None);
        let drop = |project: &[u8]| {
            drop_edges_from_label(&db, project, b"CONFIGURES", b"Route")
        };
        assert_eq!(drop(b"q").unwrap(), 0);
        assert_eq!(drop(b"p").unwrap(), 1);
        assert_eq!(drop(b"p").unwrap(), 0);
    }
}
