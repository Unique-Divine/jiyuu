//! Write what a repair found back into the staged index, in one transaction.

use crate::delta_rows::Text;
use rusqlite::{
    Connection, Error, OptionalExtension, Result as SqlResult, Transaction,
    TransactionBehavior, params,
};
use std::collections::HashMap;

/// A node of the repair's graph buffer.
#[derive(Clone, Copy)]
pub(crate) struct Node<'a> {
    pub(crate) id: i64,
    pub(crate) label: Option<&'a [u8]>,
    pub(crate) name: Option<&'a [u8]>,
    pub(crate) qualified_name: Option<&'a [u8]>,
    pub(crate) file: Option<&'a [u8]>,
    pub(crate) lines: (i32, i32),
    pub(crate) properties: Option<&'a [u8]>,
}

/// An edge of the repair's graph buffer, by the buffer's ids.
#[derive(Clone, Copy)]
pub(crate) struct Edge<'a> {
    pub(crate) ends: (i64, i64),
    pub(crate) kind: Option<&'a [u8]>,
    pub(crate) properties: Option<&'a [u8]>,
}

/// An inbound edge that was saved before the purge, by the names of its ends.
#[derive(Clone, Copy)]
pub(crate) struct Saved<'a> {
    pub(crate) source: &'a [u8],
    pub(crate) target: &'a [u8],
    pub(crate) kind: &'a [u8],
    pub(crate) properties: &'a [u8],
}

#[derive(Debug, PartialEq)]
pub(crate) enum Failure {
    Sql(Error),
    Node {
        id: i64,
        qualified_name: Vec<u8>,
        error: String,
        /// The label and name of the row that already has this id.
        owner: Option<(Vec<u8>, Vec<u8>)>,
    },
    /// The kind of the edge that could not be written.
    Edge(Vec<u8>),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Sql(error)
    }
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Written {
    pub(crate) nodes: usize,
    pub(crate) edges: usize,
    pub(crate) remapped: usize,
}

/// An open patch. Dropping it before [`Patch::finish`] undoes every write.
pub(crate) struct Patch<'db> {
    db: Transaction<'db>,
    project: &'db [u8],
    /// The highest id that was stored before the repair. Nodes up to it are
    /// proxies of stored rows.
    max_id: i64,
    /// Stored ids of new nodes whose name turned out to be stored already. A
    /// resolver named a symbol that has no proxy, so the buffer made a node
    /// for it. The stored row stays, and the edges move to it.
    stored: HashMap<i64, i64>,
    written: Written,
}

impl<'db> Patch<'db> {
    pub(crate) fn begin(
        db: &'db Connection,
        project: &'db [u8],
        max_id: i64,
    ) -> SqlResult<Self> {
        Ok(Self {
            db: Transaction::new_unchecked(db, TransactionBehavior::Immediate)?,
            project,
            max_id,
            stored: HashMap::new(),
            written: Written::default(),
        })
    }

    /// Write a new node. A node from a changed file is never stored already,
    /// because the purge removed those rows.
    pub(crate) fn node(&mut self, node: &Node<'_>) -> Result<(), Failure> {
        if node.id <= self.max_id {
            return Ok(());
        }
        let project = Text(self.project);
        if let Some(name) = node.qualified_name {
            let stored = self
                .db
                .prepare_cached(
                    "SELECT id FROM nodes \
                     WHERE project = ?1 AND qualified_name = ?2",
                )?
                .query_row(params![project, Text(name)], |row| row.get(0))
                .optional()?;
            if let Some(id) = stored {
                self.stored.insert(node.id, id);
                self.written.remapped += 1;
                return Ok(());
            }
        }
        let inserted = self
            .db
            .prepare_cached(
                "INSERT INTO nodes (id, project, label, name, qualified_name, \
                 file_path, start_line, end_line, properties) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            )?
            .execute(params![
                node.id,
                project,
                node.label.map(Text),
                node.name.map(Text),
                node.qualified_name.map(Text),
                Text(node.file.unwrap_or_default()),
                node.lines.0,
                node.lines.1,
                Text(node.properties.unwrap_or(b"{}")),
            ]);
        if let Err(error) = inserted {
            return Err(Failure::Node {
                id: node.id,
                qualified_name: node.qualified_name.unwrap_or_default().to_vec(),
                error: match error {
                    Error::SqliteFailure(_, Some(message)) => message,
                    other => other.to_string(),
                },
                owner: self.owner(node.id),
            });
        }
        self.written.nodes += 1;
        Ok(())
    }

    fn owner(&self, id: i64) -> Option<(Vec<u8>, Vec<u8>)> {
        self.db
            .query_row(
                "SELECT label, qualified_name FROM nodes WHERE id = ?1",
                [id],
                |row| {
                    let text = |column| -> SqlResult<Vec<u8>> {
                        let value = row.get_ref(column)?.as_bytes_or_null()?;
                        Ok(value.unwrap_or_default().to_vec())
                    };
                    Ok((text(0)?, text(1)?))
                },
            )
            .ok()
    }

    /// Write an edge after all nodes. The proxies come without edges, so the
    /// buffer holds only what this run found. An edge between two proxies can
    /// be new too: a file that registers a route links the handler in a second
    /// file to a route that a third file calls.
    pub(crate) fn edge(&mut self, edge: &Edge<'_>) -> Result<(), Failure> {
        let id = |id| self.stored.get(&id).copied().unwrap_or(id);
        self.db
            .prepare_cached(
                "INSERT OR IGNORE INTO edges \
                 (project, source_id, target_id, type, properties) \
                 VALUES (?1,?2,?3,?4,?5)",
            )?
            .execute(params![
                Text(self.project),
                id(edge.ends.0),
                id(edge.ends.1),
                edge.kind.map(Text),
                Text(edge.properties.unwrap_or(b"{}")),
            ])
            .map_err(|_| {
                Failure::Edge(edge.kind.unwrap_or_default().to_vec())
            })?;
        self.written.edges += 1;
        Ok(())
    }

    /// Link the saved edges again and commit. An edge whose source or target
    /// is gone matches no row, as after a full build.
    pub(crate) fn finish<'a>(
        self,
        saved: impl IntoIterator<Item = Saved<'a>>,
    ) -> Result<Written, Failure> {
        {
            let mut link = self.db.prepare(
                "INSERT OR IGNORE INTO edges \
                 (project, source_id, target_id, type, properties) \
                 SELECT ?1, s.id, t.id, ?2, ?3 FROM nodes s, nodes t \
                 WHERE s.project = ?1 AND s.qualified_name = ?4 \
                 AND t.project = ?1 AND t.qualified_name = ?5",
            )?;
            for edge in saved {
                link.execute(params![
                    Text(self.project),
                    Text(edge.kind),
                    Text(edge.properties),
                    Text(edge.source),
                    Text(edge.target),
                ])?;
            }
        }
        self.db.commit()?;
        Ok(self.written)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rows 1 and 2 have proxies. Row 3 is a macro, which has none.
    fn stored() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            r#"CREATE TABLE nodes (id INTEGER PRIMARY KEY, project TEXT,
                label TEXT NOT NULL, name TEXT, qualified_name TEXT,
                file_path TEXT, start_line INTEGER, end_line INTEGER,
                properties TEXT, UNIQUE(project, qualified_name));
            CREATE TABLE edges (project TEXT, source_id INTEGER,
                target_id INTEGER, type TEXT NOT NULL, properties TEXT,
                UNIQUE(source_id, target_id, type));
            INSERT INTO nodes VALUES
                (1, 'p', 'Function', 'a', 'a', 'a.py', 1, 1, '{}'),
                (2, 'p', 'Function', 'b', 'b', 'b.py', 1, 1, '{}'),
                (3, 'p', 'Macro', 'M', 'M', 'm.h', 1, 1, '{}');
            CREATE TRIGGER refuse BEFORE INSERT ON edges
                WHEN NEW.type = 'REFUSED'
                BEGIN SELECT RAISE(ABORT, 'refused'); END;"#,
        )
        .unwrap();
        db
    }

    fn node(id: i64, name: &str) -> Node<'_> {
        Node {
            id,
            label: Some(b"Function"),
            name: Some(name.as_bytes()),
            qualified_name: Some(name.as_bytes()),
            file: None,
            lines: (4, 9),
            properties: None,
        }
    }

    fn calls(ends: (i64, i64)) -> Edge<'static> {
        Edge {
            ends,
            kind: Some(b"CALLS"),
            properties: None,
        }
    }

    fn saved(target: &'static [u8]) -> Saved<'static> {
        Saved {
            source: b"b",
            target,
            kind: b"USAGE",
            properties: b"{}",
        }
    }

    fn edges(db: &Connection) -> String {
        db.query_row(
            "SELECT COALESCE(group_concat(source_id || type || target_id), '') \
             FROM (SELECT * FROM edges ORDER BY 2, 3, 4)",
            [],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn new_nodes_edges_and_saved_edges_are_written_once() {
        let db = stored();
        let mut patch = Patch::begin(&db, b"p", 3).unwrap();
        // Node 2 is a proxy. Node 5 is the stored macro under a new id.
        for node in [node(2, "renamed"), node(4, "new"), node(5, "M")] {
            patch.node(&node).unwrap();
        }
        for ends in [(4, 5), (1, 2), (1, 2)] {
            patch.edge(&calls(ends)).unwrap();
        }
        let written = patch.finish([saved(b"new"), saved(b"gone")]).unwrap();
        assert_eq!(
            written,
            Written {
                nodes: 1,
                edges: 3,
                remapped: 1
            }
        );
        assert_eq!(edges(&db), "1CALLS2,2USAGE4,4CALLS3");
        let new: (String, String, i64) = db
            .query_row(
                "SELECT file_path, properties, end_line FROM nodes \
                 WHERE id = 4 AND qualified_name = 'new'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(new, (String::new(), "{}".to_owned(), 9));
    }

    #[test]
    fn a_failure_names_its_cause_and_leaves_the_index_alone() {
        let db = stored();
        let mut patch = Patch::begin(&db, b"p", 2).unwrap();
        patch.edge(&calls((1, 2))).unwrap();
        let Err(Failure::Node {
            id,
            qualified_name,
            error,
            owner,
        }) = patch.node(&node(3, "new"))
        else {
            panic!("row 3 is taken");
        };
        assert_eq!((id, qualified_name), (3, b"new".to_vec()));
        assert!(error.contains("nodes.id"), "{error}");
        assert_eq!(owner, Some((b"Macro".to_vec(), b"M".to_vec())));
        drop(patch);
        assert_eq!(edges(&db), "");

        let mut patch = Patch::begin(&db, b"p", 3).unwrap();
        patch.node(&node(4, "new")).unwrap();
        // A missing type is skipped, not an error.
        patch
            .edge(&Edge {
                kind: None,
                ..calls((1, 4))
            })
            .unwrap();
        let refused = Edge {
            kind: Some(b"REFUSED"),
            ..calls((1, 4))
        };
        assert_eq!(
            patch.edge(&refused),
            Err(Failure::Edge(b"REFUSED".to_vec()))
        );
        drop(patch);
        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM nodes", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 3);
    }
}
