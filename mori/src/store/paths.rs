//! Path and neighbor queries preserve SQLite order, including across chunks.
use crate::{store_node_reads::string, store_param::Param};
use rusqlite::{Connection, params_from_iter};
use std::{
    collections::HashSet,
    ffi::{CStr, CString},
};
pub const FILES: &str = concat!(
    "SELECT DISTINCT file_path FROM nodes ",
    "WHERE project = ?1 AND label != 'Folder' ",
    "AND file_path IS NOT NULL AND file_path != '' ",
    "AND (label = 'File' OR NOT EXISTS (",
    "SELECT 1 FROM nodes WHERE project = ?1 AND label = 'File')) ",
    "ORDER BY file_path"
);
pub const CALLERS: &str = concat!(
    "SELECT DISTINCT n.name FROM edges e JOIN nodes n ON e.source_id = n.id ",
    "WHERE e.target_id = ?1 AND e.type IN ('CALLS','HTTP_CALLS','ASYNC_CALLS') ",
    "ORDER BY n.name LIMIT ?2"
);
pub const CALLEES: &str = concat!(
    "SELECT DISTINCT n.name FROM edges e JOIN nodes n ON e.target_id = n.id ",
    "WHERE e.source_id = ?1 AND e.type IN ('CALLS','HTTP_CALLS','ASYNC_CALLS') ",
    "ORDER BY n.name LIMIT ?2"
);
pub const DEPENDENTS: &[&str] = &[
    concat!(
        "SELECT DISTINCT src.file_path FROM nodes tgt",
        " CROSS JOIN edges e ON e.target_id = tgt.id",
        " CROSS JOIN nodes src ON e.source_id = src.id",
        " WHERE tgt.project = ?1 AND tgt.file_path IN ("
    ),
    concat!(
        ") AND src.file_path <> '' AND src.file_path IS NOT NULL",
        " AND src.label NOT IN ('Folder','Project')",
        " AND e.type NOT IN ('CONTAINS_FILE','CONTAINS_FOLDER')",
        " AND NOT (e.type = 'CONFIGURES' AND",
        " instr(e.properties, '\"strategy\":\"env_read\"') > 0)"
    ),
];
pub const PARTNERS: &[&str] = &[
    concat!(
        "SELECT tgt.file_path FROM nodes src",
        " CROSS JOIN edges e ON e.source_id = src.id",
        " CROSS JOIN nodes tgt ON e.target_id = tgt.id",
        " WHERE src.project = ?1 AND src.label IN ('File','Module') AND e.type = 'DEFINES'",
        " AND tgt.file_path <> src.file_path AND tgt.file_path <> ''",
        " AND json_array_length(tgt.properties, '$.variants') > 1",
        " AND src.file_path IN ("
    ),
    concat!(
        ") UNION SELECT src.file_path FROM nodes tgt",
        " CROSS JOIN edges e ON e.target_id = tgt.id",
        " CROSS JOIN nodes src ON e.source_id = src.id",
        " WHERE tgt.project = ?1 AND e.type = 'DEFINES' AND src.label IN ('File','Module')",
        " AND src.file_path <> tgt.file_path AND src.file_path <> ''",
        " AND json_array_length(tgt.properties, '$.variants') > 1",
        " AND tgt.file_path IN ("
    ),
    ")",
];
type Result = std::result::Result<Vec<CString>, &'static CStr>;
pub fn names(db: &Connection, sql: &str, args: &[Param]) -> Result {
    let mut stmt = db.prepare(sql).map_err(|_| c"")?;
    let mut rows = stmt
        .query(params_from_iter(args))
        .map_err(|_| c"row scan aborted")?;
    let mut result = Vec::new();
    while let Some(row) = rows.next().map_err(|_| c"row scan aborted")? {
        if let Some(v) = string(row, 0).map_err(|_| c"row scan aborted")? {
            result.push(v)
        }
    }
    Ok(result)
}
pub fn related(
    db: &Connection,
    project: Param,
    files: &[&[u8]],
    partners: bool,
) -> Result {
    let (parts, op) = if partners {
        (PARTNERS, c"variant_partner_files prepare")
    } else {
        (DEPENDENTS, c"dependent_files prepare")
    };
    // Exclude the entire input before the first chunk. A later chunk can
    // contain a file reached by the first one.
    let mut seen: HashSet<Vec<u8>> = files.iter().map(|p| p.to_vec()).collect();
    let mut result = Vec::new();
    for chunk in files.chunks(200) {
        let slots = (2..chunk.len() + 2)
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = parts.join(&slots);
        let mut stmt = db.prepare(&sql).map_err(|_| op)?;
        let args = std::iter::once(project)
            .chain(chunk.iter().copied().map(Param::Text));
        let mut rows = stmt.query(params_from_iter(args)).map_err(|_| c"")?;
        while let Some(row) = rows.next().map_err(|_| c"")? {
            if let Some(v) = string(row, 0).map_err(|_| c"")?
                && !v.is_empty()
                && seen.insert(v.as_bytes().to_vec())
            {
                result.push(v)
            }
        }
    }
    Ok(result)
}
