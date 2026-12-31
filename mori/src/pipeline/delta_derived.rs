//! Write back what whole-graph passes derive from a repaired index.

use crate::delta_patch::{Edge, Node};
use crate::delta_rows::Text;
use rusqlite::{Connection, Result, Transaction, TransactionBehavior, params};

/// Edges that the route pass draws from other edges (`pass_route_nodes.c`). An
/// edge without a source must not make this NULL, or `NOT` drops the row.
const ROUTE_BRIDGE: &str = "(type = 'DATA_FLOWS' OR (type = 'HANDLES' \
    AND ifnull(json_extract(properties, '$.source'), '') \
    IN ('infra_match', 'prefix_decorator_bridge')))";

fn insert_edges<'a>(
    db: &Connection,
    project: &[u8],
    edges: impl IntoIterator<Item = Edge<'a>>,
) -> Result<()> {
    let mut insert = db.prepare(
        "INSERT OR IGNORE INTO edges \
         (project, source_id, target_id, type, properties) \
         VALUES (?1,?2,?3,?4,?5)",
    )?;
    for edge in edges {
        insert.execute(params![
            Text(project),
            edge.ends.0,
            edge.ends.1,
            edge.kind.map(Text),
            edge.properties.map(Text),
        ])?;
    }
    Ok(())
}

/// Replace the edges that the route pass derives, and add the `routes` whose
/// id is at least `first_new_id`. The others are stored already.
pub(crate) fn write_routes<'a>(
    db: &Connection,
    project: &[u8],
    first_new_id: i64,
    routes: impl IntoIterator<Item = Node<'a>>,
    edges: impl IntoIterator<Item = Edge<'a>>,
) -> Result<()> {
    let db = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    db.execute(
        &format!("DELETE FROM edges WHERE project = ?1 AND {ROUTE_BRIDGE}"),
        [Text(project)],
    )?;
    {
        let mut insert = db.prepare(
            "INSERT INTO nodes (id, project, label, name, qualified_name, \
             file_path, start_line, end_line, properties) \
             VALUES (?1,?2,'Route',?3,?4,?5,?6,?7,?8)",
        )?;
        for route in routes {
            if route.id < first_new_id {
                continue;
            }
            insert.execute(params![
                route.id,
                Text(project),
                route.name.map(Text),
                route.qualified_name.map(Text),
                Text(route.file.unwrap_or_default()),
                route.lines.0,
                route.lines.1,
                route.properties.map(Text),
            ])?;
        }
    }
    insert_edges(&db, project, edges)?;
    db.commit()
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
            CREATE TABLE edges (project TEXT, source_id INTEGER,
                target_id INTEGER, type TEXT, properties TEXT,
                UNIQUE(source_id, target_id, type));
            INSERT INTO nodes VALUES
                (1, 'p', 'Route', '/old', 'r1', '', 0, 0, '{}');
            INSERT INTO edges VALUES
                ('p', 2, 1, 'HANDLES', '{}'),
                ('p', 3, 1, 'HANDLES', '{"source":"infra_match"}'),
                ('p', 4, 1, 'HANDLES', '{"source":"prefix_decorator_bridge"}'),
                ('p', 5, 1, 'DATA_FLOWS', '{}'),
                ('q', 6, 1, 'DATA_FLOWS', '{}');"#,
        )
        .unwrap();
        db
    }

    fn route(id: i64) -> Node<'static> {
        Node {
            id,
            label: Some(b"Route"),
            name: Some(b"/new"),
            qualified_name: Some(b"r"),
            file: None,
            lines: (0, 0),
            properties: Some(b"{}"),
        }
    }

    fn state(db: &Connection) -> (String, String) {
        db.query_row(
            "SELECT (SELECT group_concat(id || name, ' ') \
                     FROM (SELECT * FROM nodes ORDER BY id)), \
                    (SELECT group_concat(source_id || type || target_id, ' ') \
                     FROM (SELECT * FROM edges ORDER BY source_id))",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
    }

    #[test]
    fn derived_route_edges_are_replaced_and_new_routes_added() {
        let db = stored();
        let flow = Edge {
            ends: (7, 9),
            kind: Some(b"DATA_FLOWS"),
            properties: Some(b"{}"),
        };
        write_routes(&db, b"p", 9, [route(1), route(9)], [flow, flow]).unwrap();
        let (nodes, edges) = state(&db);
        assert_eq!(nodes, "1/old 9/new");
        assert_eq!(edges, "2HANDLES1 6DATA_FLOWS1 7DATA_FLOWS9");
    }

    #[test]
    fn a_failed_route_leaves_the_index_alone() {
        let db = stored();
        let before = state(&db);
        // Id 1 is taken.
        assert!(write_routes(&db, b"p", 1, [route(1)], []).is_err());
        assert_eq!(state(&db), before);
    }
}
