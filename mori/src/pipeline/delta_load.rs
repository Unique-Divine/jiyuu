//! Load stored nodes and edges for the passes that read the whole graph.

use crate::delta_derived::ROUTE_BRIDGE;
use crate::delta_patch::Edge;
use crate::delta_proxy::{Failure, Proxy, bytes, line};
use crate::delta_rows::Text;
use rusqlite::{Connection, Result, params};

/// Every File node, without the properties that the Git history pass writes.
const FILES: &str = "SELECT id, label, name, qualified_name, file_path, 0, 0, \
    CASE WHEN instr(properties, '\"change_count\"') > 0 \
    THEN json_remove(properties, '$.last_modified', '$.change_count') \
    ELSE properties END \
    FROM nodes WHERE project = ?1 AND label = 'File' ORDER BY id";

/// Every node. A full build adds the variants when it saves the graph, so its
/// passes do not see them.
const NODES: &str = "SELECT id, label, name, qualified_name, file_path, \
    start_line, end_line, \
    CASE WHEN instr(properties, '\"variants\":') > 0 \
    THEN json_remove(properties, '$.variants') ELSE properties END \
    FROM nodes WHERE project = ?1 ORDER BY id";

/// Give every node that `sql` finds to `put`, which returns the id that the
/// node got.
fn load_nodes(
    db: &Connection,
    project: &[u8],
    sql: &str,
    mut put: impl FnMut(&Proxy<'_>) -> i64,
) -> Result<(), Failure> {
    let mut nodes = db.prepare(sql)?;
    let mut rows = nodes.query([Text(project)])?;
    while let Some(row) = rows.next()? {
        let node = Proxy {
            id: row.get(0)?,
            label: bytes(row, 1)?.unwrap_or_default(),
            name: bytes(row, 2)?.unwrap_or_default(),
            qualified_name: bytes(row, 3)?.unwrap_or_default(),
            file: bytes(row, 4)?.unwrap_or_default(),
            lines: (line(row, 5)?, line(row, 6)?),
            properties: bytes(row, 7)?.unwrap_or(b"{}").to_vec(),
        };
        if put(&node) != node.id {
            return Err(Failure::Id(node.qualified_name.to_vec()));
        }
    }
    Ok(())
}

pub(crate) fn files(
    db: &Connection,
    project: &[u8],
    put: impl FnMut(&Proxy<'_>) -> i64,
) -> Result<(), Failure> {
    load_nodes(db, project, FILES, put)
}

/// The graph as the route, similarity and semantic passes read it: every node,
/// and then the edges that those passes follow. The edges that the route pass
/// derives are left out, because it makes them again.
pub(crate) fn related(
    db: &Connection,
    project: &[u8],
    put: impl FnMut(&Proxy<'_>) -> i64,
    mut link: impl FnMut(&Edge<'_>),
) -> Result<(), Failure> {
    load_nodes(db, project, NODES, put)?;
    let mut edges = db.prepare(&format!(
        "SELECT source_id, target_id, type, CASE WHEN type IN \
         ('HTTP_CALLS', 'ASYNC_CALLS', 'HANDLES', 'INFRA_MAPS') \
         THEN properties ELSE '{{}}' END FROM edges WHERE project = ?1 \
         AND type IN ('CALLS', 'DEFINES', 'MENTIONS', 'DEFINES_METHOD', \
         'IMPLEMENTS', 'INHERITS', 'HTTP_CALLS', 'ASYNC_CALLS', 'HANDLES', \
         'INFRA_MAPS') AND NOT {ROUTE_BRIDGE} ORDER BY id"
    ))?;
    let mut rows = edges.query([Text(project)])?;
    while let Some(row) = rows.next()? {
        link(&Edge {
            ends: (row.get(0)?, row.get(1)?),
            kind: bytes(row, 2)?,
            properties: bytes(row, 3)?,
        });
    }
    Ok(())
}

/// What the index holds of one file.
#[derive(Debug, PartialEq)]
pub(crate) struct FileState {
    pub(crate) stored: bool,
    /// It holds a node that the semantic passes weigh words from: a function,
    /// a method, or one of `DEFINITION_LABELS` in `semantic_edges/docs.rs`.
    pub(crate) defines: bool,
}

pub(crate) fn file_state(
    db: &Connection,
    project: &[u8],
    path: &[u8],
) -> Result<FileState> {
    db.query_row(
        "SELECT COALESCE(MAX(label = 'File'), 0), COALESCE(MAX(label IN \
         ('Function','Method','Class','Struct','Interface','Enum','Type', \
         'Trait','Field','Variable','Constant','Macro')), 0) \
         FROM nodes WHERE project = ?1 AND file_path = ?2",
        params![Text(project), Text(path)],
        |row| {
            Ok(FileState {
                stored: row.get(0)?,
                defines: row.get(1)?,
            })
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            r#"CREATE TABLE nodes (id INTEGER PRIMARY KEY, project TEXT,
                label TEXT, name TEXT, qualified_name TEXT, file_path TEXT,
                start_line INTEGER, end_line INTEGER, properties TEXT);
            CREATE TABLE edges (id INTEGER PRIMARY KEY, project TEXT,
                source_id INTEGER, target_id INTEGER, type TEXT,
                properties TEXT);
            INSERT INTO nodes VALUES
                (1, 'p', 'File', 'a', 'a', 'a.py', 1, 9,
                    '{"ext":"py","last_modified":5,"change_count":2}'),
                (2, 'p', 'Function', 'f', 'f', 'a.py', 3, NULL,
                    '{"x":1,"variants":[[1,2]]}'),
                (3, 'p', 'File', 'b', 'b', 'b.md', 1, 1, '{}'),
                (4, 'q', 'File', 'c', 'c', 'c.py', 1, 1, '{}');
            INSERT INTO edges VALUES
                (1, 'p', 2, 3, 'HANDLES', '{"source":"infra_match"}'),
                (2, 'p', 2, 3, 'HANDLES', '{"handler":"f"}'),
                (3, 'p', 1, 2, 'DEFINES', '{"dropped":1}'),
                (4, 'p', 1, 3, 'IMPORTS', '{}'),
                (5, 'q', 4, 4, 'CALLS', '{}');"#,
        )
        .unwrap();
        db
    }

    fn show(node: &Proxy<'_>) -> String {
        let properties = std::str::from_utf8(&node.properties).unwrap();
        format!("{} {:?} {properties}", node.id, node.lines)
    }

    #[test]
    fn files_come_without_their_history() {
        let mut seen = Vec::new();
        files(&stored(), b"p", |node| {
            seen.push(show(node));
            node.id
        })
        .unwrap();
        assert_eq!(seen, [r#"1 (0, 0) {"ext":"py"}"#, "3 (0, 0) {}"]);
    }

    #[test]
    fn passes_see_the_graph_without_what_they_derive() {
        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        related(
            &stored(),
            b"p",
            |node| {
                nodes.push(show(node));
                node.id
            },
            |edge| {
                let text = |value: Option<&[u8]>| {
                    String::from_utf8(value.unwrap().to_vec()).unwrap()
                };
                edges.push((edge.ends, text(edge.kind), text(edge.properties)));
            },
        )
        .unwrap();
        assert_eq!(nodes.len(), 3);
        assert_eq!(nodes[1], r#"2 (3, 0) {"x":1}"#);
        let handles = ((2, 3), "HANDLES".into(), r#"{"handler":"f"}"#.into());
        let defines = ((1, 2), "DEFINES".into(), "{}".into());
        assert_eq!(edges, [handles, defines]);
    }

    #[test]
    fn a_node_under_another_id_ends_the_load() {
        let mut calls = 0;
        let ended = files(&stored(), b"p", |_| {
            calls += 1;
            7
        });
        assert_eq!((ended, calls), (Err(Failure::Id(b"a".to_vec())), 1));
    }

    #[test]
    fn a_file_is_stored_and_may_define_something() {
        let db = stored();
        for (path, stored, defines) in [
            (&b"a.py"[..], true, true),
            (b"b.md", true, false),
            (b"c.py", false, false),
        ] {
            let state = file_state(&db, b"p", path).unwrap();
            assert_eq!(state, FileState { stored, defines });
        }
    }
}
