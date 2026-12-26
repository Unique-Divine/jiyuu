//! Keep SQLite's count ordering, including equal-count rows.
use super::store_param::Param;
use rusqlite::Connection;
use std::ffi::CString;

pub(super) struct Counts {
    pub name: CString,
    pub count: i32,
    pub properties: Vec<CString>,
}

pub(super) struct Scope {
    pub path: Vec<u8>,
    pub pattern: Vec<u8>,
}

pub(super) fn normalize(input: &[u8], max: usize) -> Vec<u8> {
    let input = input
        .split_at(
            input
                .iter()
                .position(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
                .unwrap_or(input.len()),
        )
        .1;
    let input = input.strip_prefix(b"./").unwrap_or(input);
    let mut path: Vec<_> = input
        .iter()
        .copied()
        .skip_while(|b| *b == b'/')
        .take(max)
        .collect();
    while matches!(path.last(), Some(b' ' | b'\t' | b'/')) {
        path.pop();
    }
    path.dedup_by(|a, b| *a == b'/' && *b == b'/');
    path
}
impl Scope {
    pub fn new(input: &[u8]) -> Option<Self> {
        let path = normalize(input, 511);
        if path.is_empty() {
            return None;
        }
        let mut pattern = path.clone();
        pattern.extend_from_slice(b"/%");
        pattern.truncate(511);
        Some(Self { path, pattern })
    }
    pub fn count(
        &self,
        db: &Connection,
        project: Param<'_>,
        edges: bool,
    ) -> i32 {
        let sql = if edges { EDGE_TOTAL } else { NODE_TOTAL };
        let Ok(mut stmt) = db.prepare(sql) else {
            return -1;
        };
        stmt.query_row(
            [project, Param::Text(&self.path), Param::Text(&self.pattern)],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or_default() as i32
    }
}

fn properties(
    db: &Connection,
    project: Param<'_>,
    name: &[u8],
    edges: bool,
) -> Vec<CString> {
    let (base, sql): (&[&str], _) = if edges {
        (&["source_id", "target_id"], EDGE_PROPS)
    } else {
        (
            &[
                "name",
                "qualified_name",
                "file_path",
                "start_line",
                "end_line",
            ],
            NODE_PROPS,
        )
    };
    let mut props: Vec<_> = base
        .iter()
        .map(|s| CString::new(*s).expect("column name"))
        .collect();
    let Ok(mut stmt) = db.prepare(sql) else {
        return props;
    };
    let Ok(mut rows) = stmt.query([project, Param::Text(name)]) else {
        return props;
    };
    while let Ok(Some(row)) = rows.next() {
        let bytes = match row.get_ref(0) {
            Ok(rusqlite::types::ValueRef::Text(b)) => b.to_vec(),
            Ok(rusqlite::types::ValueRef::Integer(n)) => {
                n.to_string().into_bytes()
            }
            _ => Vec::new(),
        };
        if let Ok(key) =
            CString::new(bytes.split(|b| *b == 0).next().unwrap_or_default())
        {
            props.push(key);
        }
    }
    props
}

pub(super) enum Error {
    Prepare,
    Scan,
}
pub(super) fn counts(
    db: &Connection,
    project: Param<'_>,
    scope: Option<&Scope>,
    edges: bool,
    with_properties: bool,
    out: &mut Vec<Counts>,
) -> Result<(), Error> {
    let sql = match (edges, scope.is_some()) {
        (false, false) => LABELS,
        (true, false) => TYPES,
        (false, true) => SCOPED_LABELS,
        (true, true) => SCOPED_TYPES,
    };
    let mut stmt = db.prepare(sql).map_err(|_| Error::Prepare)?;
    let mut rows = match scope {
        None => stmt.query([project]),
        Some(s) => {
            stmt.query([project, Param::Text(&s.path), Param::Text(&s.pattern)])
        }
    }
    .map_err(|_| Error::Prepare)?;
    while let Some(row) = rows.next().map_err(|_| Error::Scan)? {
        let text = row
            .get_ref(0)
            .map_err(|_| Error::Scan)?
            .as_bytes()
            .map_err(|_| Error::Scan)?;
        let name =
            CString::new(text.split(|v| *v == 0).next().unwrap_or_default())
                .map_err(|_| Error::Scan)?;
        let count = row.get::<_, i64>(1).map_err(|_| Error::Scan)? as i32;
        out.push(Counts {
            name,
            count,
            properties: Vec::new(),
        });
    }
    drop(rows);
    drop(stmt);
    if with_properties {
        for row in out {
            row.properties = properties(db, project, row.name.as_bytes(), edges);
        }
    }
    Ok(())
}
const SCOPED_LABELS: &str = "SELECT label, COUNT(*) FROM nodes WHERE project = ?1 AND (file_path = ? OR file_path LIKE ?) GROUP BY label ORDER BY COUNT(*) DESC;";
const NODE_TOTAL: &str = r#"SELECT COUNT(*) FROM nodes WHERE project = ?1 AND (file_path = ?2 OR file_path LIKE ?3);"#;
const EDGE_TOTAL: &str = r#"SELECT COUNT(*) FROM edges e WHERE e.project = ?1 AND EXISTS (SELECT 1 FROM nodes ns WHERE ns.id = e.source_id AND ns.project = ?1 AND (ns.file_path = ?2 OR ns.file_path LIKE ?3)) AND EXISTS (SELECT 1 FROM nodes nt WHERE nt.id = e.target_id AND nt.project = ?1 AND (nt.file_path = ?2 OR nt.file_path LIKE ?3));"#;
const LABELS: &str = r#"WITH RECURSIVE v(x) AS (SELECT MIN(label) FROM nodes WHERE project = ?1 UNION ALL SELECT (SELECT MIN(label) FROM nodes WHERE project = ?1 AND label > v.x) FROM v WHERE v.x IS NOT NULL) SELECT x, (SELECT COUNT(*) FROM nodes WHERE project = ?1 AND label = v.x) AS c FROM v WHERE x IS NOT NULL ORDER BY c DESC;"#;
const TYPES: &str = r#"WITH RECURSIVE v(x) AS (SELECT MIN(type) FROM edges WHERE project = ?1 UNION ALL SELECT (SELECT MIN(type) FROM edges WHERE project = ?1 AND type > v.x) FROM v WHERE v.x IS NOT NULL) SELECT x, (SELECT COUNT(*) FROM edges WHERE project = ?1 AND type = v.x) AS c FROM v WHERE x IS NOT NULL ORDER BY c DESC;"#;
const NODE_PROPS: &str = r#"SELECT DISTINCT je.key FROM nodes, json_each(nodes.properties) AS je WHERE nodes.project = ?1 AND nodes.label = ?2   AND nodes.properties != '{}' ORDER BY je.key LIMIT 50;"#;
const EDGE_PROPS: &str = r#"SELECT DISTINCT je.key FROM edges, json_each(edges.properties) AS je WHERE edges.project = ?1 AND edges.type = ?2   AND edges.properties != '{}' ORDER BY je.key LIMIT 50;"#;
const SCOPED_TYPES: &str = r#"SELECT e.type, COUNT(*) FROM edges e WHERE e.project = ?1 AND EXISTS (SELECT 1 FROM nodes ns WHERE ns.id = e.source_id AND ns.project = ?1 AND (ns.file_path = ?2 OR ns.file_path LIKE ?3)) AND EXISTS (SELECT 1 FROM nodes nt WHERE nt.id = e.target_id AND nt.project = ?1 AND (nt.file_path = ?2 OR nt.file_path LIKE ?3)) GROUP BY e.type ORDER BY COUNT(*) DESC;"#;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalize_preserves_native_path_bytes_and_bound() {
        assert_eq!(normalize(b" \t./a///b/  ", 511), b"a/b");
        assert_eq!(normalize(b"/\xff/b", 2), b"\xff");
        assert!(Scope::new(b".///").is_none());
    }
}
