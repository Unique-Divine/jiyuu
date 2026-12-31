//! Write back what whole-graph passes derive from a repaired index.

use crate::delta_patch::{Edge, Node};
use crate::delta_rows::Text;
use rusqlite::{Connection, Result, Transaction, TransactionBehavior, params};

/// Edges that the route pass draws from other edges (`pass_route_nodes.c`). An
/// edge without a source must not make this NULL, or `NOT` drops the row.
pub(crate) const ROUTE_BRIDGE: &str = "(type = 'DATA_FLOWS' OR (type = 'HANDLES' \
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

/// The vector of a word, by the id that the corpus gave it.
pub(crate) struct Token<'a> {
    pub(crate) id: i64,
    pub(crate) text: &'a [u8],
    pub(crate) vector: &'a [u8],
    pub(crate) idf: f32,
}

/// The tags of a node count the words of all others (`decorator_tags/mod.rs`),
/// so a repair can change them in unchanged files. `nodes` holds the id and
/// the properties of each node.
fn update_decorator_tags<'a>(
    db: &Connection,
    nodes: impl IntoIterator<Item = (i64, &'a [u8])>,
) -> Result<()> {
    let key = br#""decorators":"#;
    let mut update = db.prepare(
        "UPDATE nodes SET properties = CASE \
         WHEN json_extract(?1, '$.decorator_tags') IS NULL \
         THEN json_remove(properties, '$.decorator_tags') \
         ELSE json_set(properties, '$.decorator_tags', \
         json(json_extract(?1, '$.decorator_tags'))) END \
         WHERE id = ?2 AND json_extract(properties, '$.decorator_tags') \
         IS NOT json_extract(?1, '$.decorator_tags')",
    )?;
    for (id, properties) in nodes {
        if properties.windows(key.len()).any(|part| part == key) {
            update.execute(params![Text(properties), id])?;
        }
    }
    Ok(())
}

/// Replace all that the similarity and semantic passes store.
pub(crate) fn write_related<'a>(
    db: &Connection,
    project: &[u8],
    edges: impl IntoIterator<Item = Edge<'a>>,
    nodes: impl IntoIterator<Item = (i64, &'a [u8])>,
    vectors: impl IntoIterator<Item = (i64, &'a [u8])>,
    tokens: impl IntoIterator<Item = Token<'a>>,
) -> Result<()> {
    let db = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS node_vectors (
            node_id INTEGER PRIMARY KEY, project TEXT NOT NULL,
            vector BLOB NOT NULL);
         CREATE TABLE IF NOT EXISTS token_vectors (
            id INTEGER PRIMARY KEY, project TEXT NOT NULL,
            token TEXT NOT NULL, vector BLOB NOT NULL, idf INTEGER NOT NULL);",
    )?;
    for stale in [
        "DELETE FROM edges WHERE project = ?1 \
         AND type IN ('SIMILAR_TO', 'SEMANTICALLY_RELATED')",
        // Go and Kubernetes have their own passes for these.
        "DELETE FROM edges WHERE project = ?1 AND type = 'OVERRIDE' \
         AND source_id IN (SELECT id FROM nodes WHERE project = ?1 \
         AND label = 'Method' AND file_path NOT LIKE '%.go')",
        "DELETE FROM node_vectors WHERE project = ?1",
        "DELETE FROM token_vectors WHERE project = ?1",
    ] {
        db.execute(stale, [Text(project)])?;
    }
    insert_edges(&db, project, edges)?;
    update_decorator_tags(&db, nodes)?;
    {
        let mut insert = db.prepare(
            "INSERT INTO node_vectors (node_id, project, vector) \
             VALUES (?1,?2,?3)",
        )?;
        for (id, vector) in vectors {
            insert.execute(params![id, Text(project), vector])?;
        }
        let mut insert = db.prepare(
            "INSERT INTO token_vectors (id, project, token, vector, idf) \
             VALUES (?1,?2,?3,?4,?5)",
        )?;
        for token in tokens {
            insert.execute(params![
                token.id,
                Text(project),
                Text(token.text),
                token.vector,
                // Thousandths, as in the dump (sqlite_writer.c).
                (token.idf * 1000.0) as i64,
            ])?;
        }
    }
    db.commit()
}

/// A definition that a document section may be about.
#[derive(Clone, Copy)]
pub(crate) struct Candidate<'a> {
    pub(crate) section: &'a [u8],
    pub(crate) target: &'a [u8],
    pub(crate) rank: i32,
    pub(crate) score: f64,
    pub(crate) p: f64,
    pub(crate) evidence: &'a [u8],
}

/// Replace the candidates of the sections in `paths`, and drop those of
/// sections that are gone.
pub(crate) fn merge_doc_candidates<'a>(
    db: &Connection,
    project: &[u8],
    paths: &[&[u8]],
    candidates: impl IntoIterator<Item = Candidate<'a>>,
) -> Result<()> {
    let db = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    db.execute(
        "DELETE FROM doc_link_candidates WHERE project = ?1 AND section_qn \
         NOT IN (SELECT qualified_name FROM nodes WHERE project = ?1)",
        [Text(project)],
    )?;
    {
        let mut drop_file = db.prepare(
            "DELETE FROM doc_link_candidates WHERE project = ?1 \
             AND section_qn IN (SELECT qualified_name FROM nodes \
             WHERE project = ?1 AND file_path = ?2)",
        )?;
        for path in paths {
            drop_file.execute([Text(project), Text(path)])?;
        }
        let mut insert = db.prepare(
            "INSERT INTO doc_link_candidates (project, section_qn, \
             target_qn, rank, score, p, evidence) \
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
        )?;
        for row in candidates {
            insert.execute(params![
                Text(project),
                Text(row.section),
                Text(row.target),
                row.rank,
                row.score,
                row.p,
                Text(row.evidence),
            ])?;
        }
    }
    db.commit()
}

/// What the Branch node says.
pub(crate) struct Branch<'a> {
    pub(crate) name: Option<&'a [u8]>,
    pub(crate) qualified_name: Option<&'a [u8]>,
    pub(crate) properties: Option<&'a [u8]>,
}

/// Write the Git layer: the Branch node with its edges, the properties of
/// `files`, and the edges between files that change together.
pub(crate) fn write_git<'a>(
    db: &Connection,
    project: &[u8],
    branch: &Branch<'_>,
    files: impl IntoIterator<Item = (i64, &'a [u8])>,
    edges: impl IntoIterator<Item = Edge<'a>>,
) -> Result<()> {
    let db = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let project = Text(project);
    let properties = branch.properties.map(Text);
    db.execute(
        "UPDATE nodes SET name = ?2, qualified_name = ?3, properties = ?4 \
         WHERE project = ?1 AND label = 'Branch'",
        params![
            project,
            branch.name.map(Text),
            branch.qualified_name.map(Text),
            properties,
        ],
    )?;
    db.execute(
        "UPDATE edges SET properties = ?2 \
         WHERE project = ?1 AND type = 'HAS_BRANCH'",
        params![project, properties],
    )?;
    // The top level hangs from the Branch node.
    db.execute(
        "INSERT OR IGNORE INTO edges \
         (project, source_id, target_id, type, properties) \
         SELECT ?1, top.id, n.id, CASE n.label WHEN 'File' \
         THEN 'CONTAINS_FILE' ELSE 'CONTAINS_FOLDER' END, '{}' \
         FROM nodes top CROSS JOIN nodes n WHERE top.project = ?1 \
         AND top.label = 'Branch' AND n.project = ?1 \
         AND n.label IN ('File', 'Folder') AND instr(n.file_path, '/') = 0",
        [&project],
    )?;
    db.execute(
        "DELETE FROM edges WHERE project = ?1 AND type = 'FILE_CHANGES_WITH'",
        [&project],
    )?;
    {
        let mut update = db.prepare(
            "UPDATE nodes SET properties = ?2 \
             WHERE id = ?1 AND properties <> ?2",
        )?;
        for (id, properties) in files {
            update.execute(params![id, Text(properties)])?;
        }
        // Unlike in `insert_edges`, an edge that is still stored is an error.
        let mut insert = db.prepare(
            "INSERT INTO edges \
             (project, source_id, target_id, type, properties) \
             VALUES (?1,?2,?3,?4,?5)",
        )?;
        for edge in edges {
            insert.execute(params![
                project,
                edge.ends.0,
                edge.ends.1,
                edge.kind.map(Text),
                edge.properties.map(Text),
            ])?;
        }
    }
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
    fn what_the_semantic_passes_store_is_replaced() {
        let db = stored();
        db.execute_batch(
            r#"DELETE FROM edges;
            INSERT INTO nodes VALUES
                (2, 'p', 'Method', 'go', 'm2', 'a.go', 0, 0, '{}'),
                (3, 'p', 'Method', 'py', 'm3', 'a.py', 0, 0,
                    '{"decorators":["@x"],"decorator_tags":["old"]}'),
                (4, 'p', 'Method', 'py', 'm4', 'b.py', 0, 0,
                    '{"decorators":["@y"],"decorator_tags":["old"]}');
            INSERT INTO edges VALUES
                ('p', 1, 2, 'SIMILAR_TO', '{}'),
                ('p', 2, 3, 'OVERRIDE', '{}'),
                ('p', 3, 2, 'OVERRIDE', '{}'),
                ('p', 4, 2, 'CALLS', '{}');"#,
        )
        .unwrap();
        let edge = Edge {
            ends: (9, 4),
            kind: Some(b"SIMILAR_TO"),
            properties: Some(b"{}"),
        };
        let nodes: [(i64, &[u8]); 3] = [
            // Without decorators, the tags are not looked at.
            (2, br#"{"decorator_tags":["no"]}"#),
            (3, br#"{"decorators":["@x"],"decorator_tags":["new"]}"#),
            (4, br#"{"decorators":["@y"]}"#),
        ];
        // The second run replaces the vectors of the first.
        for id in [5, 6] {
            let token = Token {
                id,
                text: b"cart",
                vector: &[7, 0],
                idf: 1.2345,
            };
            let vector: (i64, &[u8]) = (id, &[1, 0, 255]);
            write_related(&db, b"p", [edge], nodes, [vector], [token]).unwrap();
        }
        assert_eq!(state(&db).1, "2OVERRIDE3 4CALLS2 9SIMILAR_TO4");
        let stored: String = db
            .query_row(
                "SELECT (SELECT group_concat(properties, ' ') FROM \
                         (SELECT * FROM nodes WHERE id > 1 ORDER BY id)) \
                 || (SELECT group_concat(node_id || hex(vector)) \
                     FROM node_vectors) \
                 || (SELECT group_concat(id || token || hex(vector) || idf) \
                     FROM token_vectors)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            stored,
            concat!(
                r#"{} {"decorators":["@x"],"decorator_tags":["new"]} "#,
                r#"{"decorators":["@y"]}"#,
                "60100FF",
                "6cart07001234"
            )
        );
    }

    #[test]
    fn candidates_of_changed_and_missing_sections_are_replaced() {
        let db = stored();
        db.execute_batch(
            "CREATE TABLE doc_link_candidates (project TEXT, section_qn TEXT,
                target_qn TEXT, rank INTEGER, score REAL, p REAL,
                evidence TEXT, PRIMARY KEY (project, section_qn, rank));
            INSERT INTO nodes VALUES
                (2, 'p', 'Section', 's', 'kept', 'a.md', 0, 0, '{}'),
                (3, 'p', 'Section', 's', 'changed', 'b.md', 0, 0, '{}');
            INSERT INTO doc_link_candidates VALUES
                ('p', 'kept', 't', 1, 1, 1, ''),
                ('p', 'changed', 't', 1, 1, 1, ''),
                ('p', 'changed', 't', 2, 1, 1, ''),
                ('p', 'gone', 't', 1, 1, 1, ''),
                ('q', 'gone', 't', 1, 1, 1, '');",
        )
        .unwrap();
        let new = Candidate {
            section: b"changed",
            target: b"new",
            rank: 1,
            score: 2.5,
            p: 0.75,
            evidence: b"{}",
        };
        let rows = || -> String {
            db.query_row(
                "SELECT group_concat(project || section_qn || target_qn \
                 || rank || p, ' ') FROM (SELECT * FROM doc_link_candidates \
                 ORDER BY project, section_qn, rank)",
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        merge_doc_candidates(&db, b"p", &[b"b.md", b"c.md"], [new]).unwrap();
        let expected = "pchangednew10.75 pkeptt11.0 qgonet11.0";
        assert_eq!(rows(), expected);
        // Two rows with one rank: nothing is written.
        let twice = [new, new];
        assert!(merge_doc_candidates(&db, b"p", &[b"b.md"], twice).is_err());
        assert_eq!(rows(), expected);
    }

    #[test]
    fn the_git_layer_is_replaced_or_left_alone() {
        let db = stored();
        db.execute_batch(
            r#"DELETE FROM nodes; DELETE FROM edges;
            INSERT INTO nodes VALUES
                (1, 'p', 'Branch', 'old', 'b.old', '', 0, 0, '{}'),
                (2, 'p', 'File', 'a', 'a', 'a.py', 0, 0, '{}'),
                (3, 'p', 'File', 'b', 'b', 'd/b.py', 0, 0, '{}'),
                (4, 'p', 'Folder', 'd', 'd', 'd', 0, 0, '{}');
            INSERT INTO edges VALUES
                ('p', 0, 1, 'HAS_BRANCH', '{}'),
                ('p', 3, 2, 'FILE_CHANGES_WITH', '{}');"#,
        )
        .unwrap();
        let branch = Branch {
            name: Some(b"main"),
            qualified_name: Some(b"b.main"),
            properties: Some(b"{\"head\":1}"),
        };
        let files: [(i64, &[u8]); 1] = [(2, b"{\"changes\":4}")];
        let pair = Edge {
            ends: (2, 3),
            kind: Some(b"FILE_CHANGES_WITH"),
            properties: Some(b"{}"),
        };
        let all = || -> String {
            db.query_row(
                "SELECT (SELECT group_concat(name || properties, ' ') \
                         FROM (SELECT * FROM nodes ORDER BY id)) || ' ' || \
                        (SELECT group_concat(source_id || type || target_id \
                         || properties, ' ') FROM (SELECT * FROM edges \
                         ORDER BY source_id, target_id))",
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        write_git(&db, b"p", &branch, files, [pair]).unwrap();
        let expected = concat!(
            r#"main{"head":1} a{"changes":4} b{} d{} "#,
            r#"0HAS_BRANCH1{"head":1} 1CONTAINS_FILE2{} "#,
            r#"1CONTAINS_FOLDER4{} 2FILE_CHANGES_WITH3{}"#,
        );
        assert_eq!(all(), expected);
        // One pair twice is an error, and the new properties go with it.
        let files: [(i64, &[u8]); 1] = [(2, b"{}")];
        assert!(write_git(&db, b"p", &branch, files, [pair, pair]).is_err());
        assert_eq!(all(), expected);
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
