//! What the project's graph says about the matches: the node that contains a
//! line, and how many calls a node takes part in.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_int};

use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Connection, Row, Statement, ToSql, params_from_iter};

const NODE_QUERY: &str =
    "SELECT id, label, qualified_name, file_path, start_line, end_line
    FROM nodes WHERE project = ?1 AND file_path = ?2";
const MAX_LINE_SPAN: i64 = 999_999;

pub(super) struct Node {
    pub(super) id: i64,
    pub(super) label: CString,
    pub(super) qualified_name: CString,
    pub(super) file_path: CString,
    pub(super) start_line: c_int,
    pub(super) end_line: c_int,
}

/// Finds the node of a line in one file at a time.
pub(super) struct Attribution<'db> {
    query: Statement<'db>,
    nodes: Vec<Node>,
}

impl<'db> Attribution<'db> {
    pub(super) fn new(graph: &'db Connection) -> rusqlite::Result<Self> {
        Ok(Self {
            query: graph.prepare(NODE_QUERY)?,
            nodes: Vec::new(),
        })
    }

    /// Read the nodes of `file`. Without them its hits are raw matches.
    pub(super) fn load(
        &mut self,
        project: &CStr,
        file: &CStr,
    ) -> rusqlite::Result<()> {
        self.nodes.clear();
        self.nodes = self
            .query
            .query_map([Text(project), Text(file)], node)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(())
    }

    /// The smallest node around `line`.
    pub(super) fn find(&self, line: c_int) -> Option<&Node> {
        self.nodes
            .iter()
            .filter(|node| node.start_line <= line && line <= node.end_line)
            .map(|node| {
                (i64::from(node.end_line) - i64::from(node.start_line), node)
            })
            .filter(|(span, _)| *span <= MAX_LINE_SPAN)
            .min_by_key(|(span, node)| {
                (*span, node.qualified_name.as_bytes(), node.id)
            })
            .map(|(_, node)| node)
    }
}

/// Text that need not be UTF-8.
struct Text<'a>(&'a CStr);

impl ToSql for Text<'_> {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(ValueRef::Text(self.0.to_bytes())))
    }
}

fn node(row: &Row<'_>) -> rusqlite::Result<Node> {
    // As the C store copies a column: up to the first NUL, and NULL is empty.
    let text = |index| -> rusqlite::Result<_> {
        let bytes = match row.get_ref(index)? {
            ValueRef::Text(bytes) | ValueRef::Blob(bytes) => bytes,
            _ => &[],
        };
        let bytes = bytes.split(|&byte| byte == 0).next().unwrap_or_default();
        Ok(CString::new(bytes).expect("cut at the NUL"))
    };
    let line = |index| -> rusqlite::Result<_> {
        Ok(match row.get_ref(index)? {
            ValueRef::Integer(line) => line as c_int,
            _ => 0,
        })
    };
    Ok(Node {
        id: row.get(0)?,
        label: text(1)?,
        qualified_name: text(2)?,
        file_path: text(3)?,
        start_line: line(4)?,
        end_line: line(5)?,
    })
}

/// The incoming and outgoing calls of each node in `ids`, in that order.
pub(super) fn count_calls(
    graph: &Connection,
    ids: &[i64],
) -> rusqlite::Result<Vec<(c_int, c_int)>> {
    let positions: HashMap<i64, usize> = ids
        .iter()
        .enumerate()
        .map(|(index, &id)| (id, index))
        .collect();
    let placeholders = vec!["?"; ids.len()].join(",");
    let count = |column: &str| -> rusqlite::Result<_> {
        let mut counts = vec![0; ids.len()];
        let mut statement = graph.prepare(&format!(
            "SELECT {column}, COUNT(*) FROM edges \
             WHERE {column} IN ({placeholders}) AND type = 'CALLS' \
             GROUP BY {column}"
        ))?;
        let mut rows = statement.query(params_from_iter(ids))?;
        while let Some(row) = rows.next()? {
            if let Some(&index) = positions.get(&row.get(0)?) {
                counts[index] = row.get::<_, i64>(1)? as c_int;
            }
        }
        Ok(counts)
    };
    let inbound = count("target_id")?;
    Ok(inbound.into_iter().zip(count("source_id")?).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_inclusive_ranges_and_breaks_ties_by_name_then_id() {
        let graph = Connection::open_in_memory().unwrap();
        graph
            .execute_batch(
                "CREATE TABLE nodes(id, project, label, qualified_name, file_path, start_line, end_line);
             INSERT INTO nodes VALUES
               (1,'p','Class','outer','a.py',1,20),
               (2,'p','Method','z','a.py',4,6),
               (4,'p','Method','a','a.py',4,6),
               (3,'p','Method','a','a.py',4,6),
               (5,'p','Method','b','a.py',8,8),
               (6,'p','File','wide','a.py',21,1000021),
               (7,'p','File','edge','a.py',22,1000021),
               (8,'other','Function','other','a.py',7,7),
               (9,'p',NULL,CAST(x'61ff0062' AS TEXT),'b.py',7,7);",
            )
            .unwrap();
        let mut reader = Attribution::new(&graph).unwrap();
        reader.load(c"p", c"a.py").unwrap();
        for (line, expected) in [
            (0, None),
            (1, Some(1)),
            (4, Some(3)),
            (6, Some(3)),
            (7, Some(1)),
            (8, Some(5)),
            (21, None),
            (22, Some(7)),
            (1000021, Some(7)),
        ] {
            assert_eq!(
                reader.find(line).map(|node| node.id),
                expected,
                "line {line}"
            );
        }
        reader.load(c"p", c"b.py").unwrap();
        let node = reader.find(7).unwrap();
        assert_eq!((node.id, node.label.as_c_str()), (9, c""));
        assert_eq!(node.qualified_name.as_bytes(), b"a\xff");
        reader.load(c"p", c"empty").unwrap();
        assert!(reader.find(7).is_none());

        reader.load(c"p", c"a.py").unwrap();
        graph.execute_batch("DROP TABLE nodes").unwrap();
        assert!(reader.load(c"p", c"a.py").is_err());
        assert!(reader.find(7).is_none());
    }

    #[test]
    fn counts_calls_in_input_order_and_keeps_zero_degrees() {
        let graph = Connection::open_in_memory().unwrap();
        graph
            .execute_batch(
                "CREATE TABLE edges(source_id INTEGER, target_id INTEGER, type TEXT);
                 INSERT INTO edges VALUES (1,2,'CALLS'), (1,3,'CALLS'),
                 (2,1,'CALLS'), (1,2,'USAGE'), (4,2,'CALLS');",
            )
            .unwrap();
        assert_eq!(
            count_calls(&graph, &[2, 1, 5]).unwrap(),
            [(2, 1), (1, 2), (0, 0)]
        );
    }
}
