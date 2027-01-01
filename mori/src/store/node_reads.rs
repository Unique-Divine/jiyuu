//! File spans and overload lookups preserve the native SQL and SQLite row order.
use super::store_param::Param;
use rusqlite::{
    Connection, Row,
    types::{ToSqlOutput, ValueRef},
};
use std::ffi::{CStr, CString};

pub(super) struct Node {
    pub id: i64,
    pub fields: [Option<CString>; 6],
    pub start: i32,
    pub end: i32,
}

pub(super) enum Query<'a> {
    Overlap(Option<&'a [u8]>, i32, i32),
    Variants(&'a [u8]),
    Suffix(&'a [u8]),
    Base(&'a [u8], bool),
}

fn pattern(text: &[u8], tail: &[u8]) -> Vec<u8> {
    let mut result = b"%.".to_vec();
    for &b in text {
        if matches!(b, b'%' | b'_' | b'\\') {
            result.push(b'\\');
        }
        result.push(b);
    }
    result.extend_from_slice(tail);
    result
}

fn text(v: Option<&[u8]>) -> Param<'_> {
    v.map_or(Param::Null, Param::Text)
}

pub(super) fn string(
    row: &rusqlite::Row<'_>,
    idx: usize,
) -> rusqlite::Result<Option<CString>> {
    row.get_ref(idx)?
        .as_bytes_or_null()?
        .map(|b| {
            Ok(CString::new(
                b.split(|v| *v == 0).next().unwrap_or_default(),
            )?)
        })
        .transpose()
}

// sqlite3_column_int accepts numeric prefixes in text and blobs and
// narrows the result to 32 bits. Keep the scan SQL and its plan unchanged.
fn line(db: &Connection, value: ValueRef<'_>) -> rusqlite::Result<i32> {
    let n = match value {
        ValueRef::Null => 0,
        ValueRef::Integer(n) => n,
        other => db
            .prepare_cached("SELECT CAST(?1 AS INTEGER)")?
            .query_row([ToSqlOutput::Borrowed(other)], |r| r.get::<_, i64>(0))?,
    };
    Ok(n as i32)
}

impl Node {
    pub(super) fn read(
        db: &Connection,
        row: &Row<'_>,
    ) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            fields: [
                string(row, 1)?,
                string(row, 2)?,
                string(row, 3)?,
                string(row, 4)?,
                string(row, 5)?,
                string(row, 8)?,
            ],
            start: line(db, row.get_ref(6)?)?,
            end: line(db, row.get_ref(7)?)?,
        })
    }

    fn matches(
        &self,
        base: &[u8],
        suffix: bool,
        base_len: fn(&CStr, &CStr) -> usize,
    ) -> bool {
        let (Some(name), Some(qn)) = (&self.fields[2], &self.fields[3]) else {
            return false;
        };
        let n = base_len(qn, name);
        let qn = qn.as_bytes();
        if n >= qn.len() {
            return false;
        }
        if !suffix {
            return qn[..n] == *base;
        }
        n > base.len()
            && qn[n - base.len() - 1] == b'.'
            && qn[n - base.len()..n].eq_ignore_ascii_case(base)
    }
}

pub(super) fn read(
    db: &Connection,
    project: Option<&[u8]>,
    query: Query<'_>,
    base_len: fn(&CStr, &CStr) -> usize,
) -> Result<Vec<Node>, &'static CStr> {
    let scoped = usize::from(project.is_some());
    let (lo, hi);
    let mut args = Vec::new();
    if project.is_some() {
        args.push(text(project));
    }
    let (sql, error) = match query {
        Query::Overlap(file, start, end) => {
            args = vec![
                text(project),
                text(file),
                Param::Integer(start.into()),
                Param::Integer(end.into()),
            ];
            (OVERLAP, c"overlap prepare")
        }
        Query::Variants(file) => {
            args.push(Param::Text(file));
            (VARIANTS, c"variant spans prepare")
        }
        Query::Suffix(suffix) => {
            lo = pattern(suffix, b"");
            args.extend([Param::Text(&lo), Param::Text(suffix)]);
            ([SUFFIX_ANY, SUFFIX_PROJECT][scoped], c"qn_suffix prepare")
        }
        Query::Base(base, suffix) => {
            (lo, hi) = if suffix {
                (pattern(base, b"(%"), pattern(base, b"<%"))
            } else {
                ([base, b"("].concat(), [base, b"="].concat())
            };
            args.extend([Param::Text(&lo), Param::Text(&hi)]);
            (
                [
                    [BASE_ANY, BASE_PROJECT],
                    [BASE_SUFFIX_ANY, BASE_SUFFIX_PROJECT],
                ][usize::from(suffix)][scoped],
                c"qn_base prepare",
            )
        }
    };
    let mut stmt = db.prepare(sql).map_err(|_| error)?;
    let mut result = Vec::new();
    let rows = stmt
        .query_map(rusqlite::params_from_iter(args), |row| Node::read(db, row))
        .map_err(|_| c"row scan aborted")?;
    for row in rows {
        let node = row.map_err(|_| c"row scan aborted")?;
        if let Query::Base(base, suffix) = query
            && !node.matches(base, suffix, base_len)
        {
            continue;
        }
        result.push(node);
    }
    Ok(result)
}

const OVERLAP: &str = r#"SELECT id, project, label, name, qualified_name, file_path, start_line, end_line, properties FROM nodes WHERE project = ?1 AND file_path = ?2 AND label NOT IN ('Module', 'Package', 'File', 'Folder') AND start_line <= ?4 AND end_line >= ?3 ORDER BY start_line"#;
const VARIANTS: &str = r#"SELECT n.id, n.project, n.label, n.name, n.qualified_name, n.file_path, CAST(json_extract(v.value, '$.start_line') AS INTEGER), CAST(json_extract(v.value, '$.end_line') AS INTEGER), n.properties FROM nodes n, json_each(n.properties, '$.variants') v WHERE n.id IN (  SELECT id FROM nodes WHERE project = ?1 AND file_path = ?2   AND json_array_length(properties, '$.variants') > 1  UNION SELECT tgt.id FROM nodes src   CROSS JOIN edges e ON e.source_id = src.id   CROSS JOIN nodes tgt ON tgt.id = e.target_id   WHERE src.project = ?1 AND src.file_path = ?2 AND src.label IN ('File','Module')   AND e.type = 'DEFINES' AND tgt.file_path <> ?2   AND json_array_length(tgt.properties, '$.variants') > 1) AND json_extract(v.value, '$.file_path') = ?2 UNION ALL SELECT tgt.id, tgt.project, tgt.label, tgt.name, tgt.qualified_name, tgt.file_path, 0, 0, tgt.properties FROM nodes src   CROSS JOIN edges e ON e.source_id = src.id   CROSS JOIN nodes tgt ON tgt.id = e.target_id   WHERE src.project = ?1 AND src.file_path = ?2 AND src.label IN ('File','Module')   AND e.type = 'DEFINES' AND tgt.file_path <> ?2 AND tgt.file_path NOT LIKE '<%'   AND NOT EXISTS (SELECT 1 FROM json_each(tgt.properties, '$.variants') p WHERE json_extract(p.value, '$.file_path') = ?2) ORDER BY 1, 7, 8"#;
const SUFFIX_PROJECT: &str = r#"SELECT id, project, label, name, qualified_name, file_path, start_line, end_line, properties FROM nodes WHERE project = ?1 AND (qualified_name LIKE ?2 ESCAPE '\' OR qualified_name = ?3)"#;
const SUFFIX_ANY: &str = r#"SELECT id, project, label, name, qualified_name, file_path, start_line, end_line, properties FROM nodes WHERE (qualified_name LIKE ?1 ESCAPE '\' OR qualified_name = ?2)"#;
const BASE_ANY: &str = r#"SELECT id, project, label, name, qualified_name, file_path, start_line, end_line, properties FROM nodes WHERE qualified_name >= ?1 AND qualified_name < ?2"#;
const BASE_PROJECT: &str = r#"SELECT id, project, label, name, qualified_name, file_path, start_line, end_line, properties FROM nodes WHERE project = ?1 AND qualified_name >= ?2 AND qualified_name < ?3"#;
const BASE_SUFFIX_ANY: &str = r#"SELECT id, project, label, name, qualified_name, file_path, start_line, end_line, properties FROM nodes WHERE (qualified_name LIKE ?1 ESCAPE '\' OR qualified_name LIKE ?2 ESCAPE '\')"#;
const BASE_SUFFIX_PROJECT: &str = r#"SELECT id, project, label, name, qualified_name, file_path, start_line, end_line, properties FROM nodes WHERE project = ?1 AND (qualified_name LIKE ?2 ESCAPE '\' OR qualified_name LIKE ?3 ESCAPE '\')"#;
