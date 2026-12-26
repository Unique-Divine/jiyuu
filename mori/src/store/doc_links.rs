//! The unresolved-link table is created only on publication. Old stores
//! may omit it and a read must leave their schema untouched.
use crate::{store_node_reads::string, store_param::Param};
use rusqlite::{Connection, params};
use std::ffi::{CStr, CString};
pub type Result<T> = std::result::Result<T, &'static CStr>;
pub struct Link<T> {
    pub path: T,
    pub line: i32,
    pub syntax: T,
    pub raw: T,
    pub reason: T,
}
const DDL: &str = concat!(
    "CREATE TABLE IF NOT EXISTS doc_link_unresolved (",
    "  project TEXT NOT NULL,",
    "  rel_path TEXT NOT NULL,",
    "  line INTEGER NOT NULL DEFAULT 0,",
    "  syntax TEXT NOT NULL DEFAULT '',",
    "  raw TEXT NOT NULL DEFAULT '',",
    "  reason TEXT NOT NULL",
    ");",
    "CREATE INDEX IF NOT EXISTS idx_doc_link_unresolved_path ",
    "ON doc_link_unresolved(project, rel_path);"
);

pub fn replace<'a>(
    db: &Connection,
    project: Param,
    rows: impl Iterator<Item = Link<Param<'a>>>,
    report: impl FnOnce(&CStr),
) -> Result<()> {
    db.execute_batch(DDL)
        .and_then(|_| db.execute_batch("BEGIN;"))
        .map_err(|_| c"exec")?;
    let write = || {
        db.prepare("DELETE FROM doc_link_unresolved WHERE project = ?1;")
            .map_err(|_| c"doc_links delete prepare")?
            .execute([project])
            .map_err(|_| c"doc_links delete")?;
        let mut insert=db.prepare("INSERT INTO doc_link_unresolved (project, rel_path, line, syntax, raw, reason) VALUES (?1, ?2, ?3, ?4, ?5, ?6);").map_err(|_|c"doc_links insert prepare")?;
        for r in rows {
            insert
                .execute(params![
                    project, r.path, r.line, r.syntax, r.raw, r.reason
                ])
                .map_err(|_| c"doc_links insert")?;
        }
        Ok(())
    };
    if let Err(err) = write() {
        report(err);
        let _ = db.execute_batch("ROLLBACK;");
        return Err(c"");
    }
    db.execute_batch("COMMIT;").map_err(|_| c"exec")
}
pub fn links(
    db: &Connection,
    project: Param,
    limit: Option<i32>,
) -> Result<Vec<Link<CString>>> {
    let sql = if limit.is_some() {
        "SELECT rel_path, line, syntax, raw, reason FROM doc_link_unresolved WHERE project = ?1 ORDER BY reason, rel_path, line, raw LIMIT ?2;"
    } else {
        "SELECT rel_path, line, syntax, raw, reason FROM doc_link_unresolved WHERE project = ?1 ORDER BY rel_path, line, raw, syntax, reason;"
    };
    let mut stmt = db.prepare(sql).map_err(|_| c"doc_links get prepare")?;
    let mut rows = match limit {
        Some(limit) => stmt.query(params![project, limit]),
        None => stmt.query([project]),
    }
    .map_err(|_| c"doc_links scan")?;
    let mut out = Vec::new();
    while let Some(r) = rows.next().map_err(|_| c"doc_links scan")? {
        let text = |i| string(r, i).ok().flatten().ok_or(c"doc_links scan");
        out.push(Link {
            path: text(0)?,
            line: r.get(1).unwrap_or_default(),
            syntax: text(2)?,
            raw: text(3)?,
            reason: text(4)?,
        });
    }
    Ok(out)
}
pub fn reasons(db: &Connection, project: Param) -> Result<Vec<(CString, i32)>> {
    db.prepare("SELECT reason, COUNT(*) FROM doc_link_unresolved WHERE project = ?1 GROUP BY reason ORDER BY reason;")
 .map_err(|_|c"doc_links summary prepare")?
 .query_map([project],|r|Ok((string(r,0)?.unwrap_or_default(),r.get(1)?)))
 .and_then(|rows|rows.collect()).map_err(|_|c"doc_links summary scan")
}
