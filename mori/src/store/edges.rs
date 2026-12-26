//! Keep the index-selected order for the five unranked edge queries.
use crate::{store_node_reads::string, store_param::Param};
use rusqlite::{Connection, params, params_from_iter};
use std::ffi::{CStr, CString};

pub const UPSERT: &CStr = c"INSERT INTO edges (project, source_id, target_id, type, properties) VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(source_id, target_id, type, local_name_gen) DO UPDATE SET properties = json_patch(properties, ?5) RETURNING id;";
macro_rules! select {
    ($filter:literal) => {
        concat!("SELECT id, project, source_id, target_id, type, properties FROM edges WHERE ", $filter)
    };
}
pub const SOURCE: &str = select!("source_id = ?1;");
pub const TARGET: &str = select!("target_id = ?1;");
pub const SOURCE_TYPE: &str = select!("source_id = ?1 AND type = ?2;");
pub const TARGET_TYPE: &str = select!("target_id = ?1 AND type = ?2;");
pub const TYPE: &str = select!("project = ?1 AND type = ?2;");
pub const URL: &str = select!("project = ?1 AND properties LIKE ?2");
pub fn pattern(keyword: &[u8]) -> Vec<u8> {
    let mut value = b"%\"url_path\":\"%".to_vec();
    value.extend_from_slice(&keyword[..keyword.len().min(511)]);
    value.extend_from_slice(b"%\"%");
    value.truncate(511);
    value
}
pub struct Row {
    pub id: i64,
    pub source: i64,
    pub target: i64,
    pub fields: [Option<CString>; 3],
}
pub fn list(
    db: &Connection,
    sql: &str,
    args: &[Param],
) -> Result<Vec<Row>, &'static CStr> {
    db.prepare_cached(sql)
        .map_err(|_| {
            if sql == URL {
                c"url_path prepare"
            } else {
                c"prepare"
            }
        })?
        .query_map(params_from_iter(args), |row| {
            Ok(Row {
                id: row.get(0)?,
                source: row.get(2)?,
                target: row.get(3)?,
                fields: [string(row, 1)?, string(row, 4)?, string(row, 5)?],
            })
        })
        .and_then(|rows| rows.collect())
        .map_err(|_| c"row scan aborted")
}
pub fn calls(
    db: &Connection,
    project: Param,
    limit: i32,
    mut push: impl FnMut(i64, i64) -> bool,
) -> Result<bool, &'static CStr> {
    let mut stmt = db
        .prepare(concat!(
            "SELECT e.source_id, e.target_id FROM edges e ",
            "JOIN nodes ns ON ns.id = e.source_id ",
            "JOIN nodes nt ON nt.id = e.target_id ",
            "WHERE e.project = ?1 AND e.type = 'CALLS' ",
            "  AND ns.label IN ('Function','Method') ",
            "  AND nt.label IN ('Function','Method') ",
            "ORDER BY e.source_id, e.target_id LIMIT ?2;"
        ))
        .map_err(|_| c"fetch_call_edges prepare")?;
    let sentinel = if limit > 0 { i64::from(limit) + 1 } else { -1 };
    let scan = c"fetch_call_edges scan";
    let rows = stmt
        .query_map(params![project, sentinel], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .map_err(|_| scan)?;
    for (i, row) in rows.enumerate() {
        let (src, tgt) = row.map_err(|_| scan)?;
        if limit > 0 && i == limit as usize {
            return Ok(true);
        }
        if !push(src, tgt) {
            return Err(c"fetch_call_edges: out of memory");
        }
    }
    Ok(false)
}
pub fn degree(db: &Connection, id: i64) -> [i32; 2] {
    [
        "SELECT COUNT(*) FROM edges WHERE target_id = ?1 AND type = 'CALLS'",
        "SELECT COUNT(*) FROM edges WHERE source_id = ?1 AND type = 'CALLS'",
    ]
    .map(|sql| {
        db.query_row(sql, [id], |r| r.get::<_, i64>(0))
            .unwrap_or_default() as i32
    })
}
