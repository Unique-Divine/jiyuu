//! Coverage rows, publication metadata and the derived missed-files graph
//! share one transaction. Queries preserve SQLite's original row order.
use crate::{store_node_reads::string, store_param::Param};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use std::{
    ffi::{CStr, CString},
    time::Instant,
};
#[path = "coverage_shadow.rs"]
mod shadow;
#[path = "coverage_sql.rs"]
pub(super) mod sql;
pub use shadow::Writer;
pub type Result<T> = std::result::Result<T, &'static CStr>;
pub type Row<T> = [T; 3];
pub struct Meta<T> {
    pub fields: [T; 5],
    pub stored: i32,
    pub total: i32,
    pub version: i32,
    pub hashes: bool,
    pub unresolved: bool,
    pub checkout: Option<T>,
}
pub fn read(
    db: &Connection,
    project: &[u8],
    target: Option<(&str, &[u8])>,
) -> Result<Vec<Row<Option<CString>>>> {
    let (sql, prepare, scan) = match target {
        Some((sql, _)) => {
            (sql, c"coverage targeted prepare", c"coverage targeted scan")
        }
        None => (sql::ALL, c"coverage get prepare", c"row scan aborted"),
    };
    let mut stmt = db.prepare(sql).map_err(|_| prepare)?;
    let args = std::iter::once(Param::Text(project))
        .chain(target.map(|(_, key)| Param::Text(key)));
    stmt.query_map(params_from_iter(args), |r| {
        // Full scans preserve nullable detail. Targeted queries require
        // all three fields, even on legacy stores.
        let row = [string(r, 0)?, string(r, 1)?, string(r, 2)?];
        if target.is_some() && row.iter().any(Option::is_none) {
            return Err(rusqlite::Error::InvalidQuery);
        }
        Ok(row)
    })
    .and_then(|rows| rows.collect())
    .map_err(|_| scan)
}
pub fn has_candidate(
    db: &Connection,
    project: &[u8],
    key: &[u8],
) -> Result<bool> {
    db.prepare(sql::HAS_CANDIDATE)
        .map_err(|_| c"unresolved candidate lookup prepare")?
        .exists([Param::Text(project), Param::Text(key)])
        .map_err(|_| c"unresolved candidate lookup")
}
pub fn metadata(
    db: &Connection,
    project: &[u8],
) -> Result<Option<Meta<CString>>> {
    let project = Param::Text(project);
    let mut stmt = db
        .prepare(sql::META)
        .or_else(|_| db.prepare(sql::LEGACY_META))
        .map_err(|_| c"coverage meta get prepare")?;
    let mut value = stmt
        .query_row([project], |r| {
            let field = |i| string(r, i)?.ok_or(rusqlite::Error::InvalidQuery);
            Ok(Meta {
                fields: [field(0)?, field(1)?, field(2)?, field(3)?, field(4)?],
                stored: r.get(5)?,
                total: r.get(6)?,
                version: r.get(7)?,
                hashes: r.get(8)?,
                unresolved: r.get(9)?,
                checkout: None,
            })
        })
        .optional()
        .map_err(|_| c"coverage meta get")?;
    drop(stmt);
    if let Some(meta) = &mut value
        && db.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'index_checkout';").and_then(|mut s| s.exists([])).unwrap_or(false)
    {
        meta.checkout = db
            .prepare(sql::CHECKOUT)
            .map_err(|_| c"index checkout read prepare")?
            .query_row([project], |r| string(r, 0))
            .optional()
            .map_err(|_| c"index checkout read")?
            .flatten()
            .filter(|s| !s.is_empty());
    }
    Ok(value)
}

fn run(
    db: &Connection,
    sql: &str,
    args: impl rusqlite::Params,
    prepare: &'static CStr,
    step: &'static CStr,
) -> Result<()> {
    db.prepare(sql)
        .map_err(|_| prepare)?
        .execute(args)
        .map_err(|_| step)?;
    Ok(())
}
fn metadata_write(
    db: &Connection,
    p: Param,
    meta: Option<Meta<&[u8]>>,
    now: &[u8],
) -> Result<()> {
    let mut sha = None;
    if let Some(meta) = meta {
        let [_, generation, mode, at, status] = meta.fields;
        let at = if at.is_empty() {
            now
        } else {
            &at[..at.len().min(63)]
        };
        let generation = if generation.is_empty() {
            at
        } else {
            generation
        };
        let mode = if mode.is_empty() { b"unknown" } else { mode };
        let status = if status.is_empty() {
            b"unavailable"
        } else {
            status
        };
        run(
            db,
            sql::META_WRITE,
            params![
                p,
                Param::Text(generation),
                Param::Text(mode),
                Param::Text(at),
                Param::Text(status),
                meta.stored.max(0),
                meta.total.max(0),
                meta.version.max(1),
                meta.hashes,
                meta.unresolved
            ],
            c"coverage meta upsert prepare",
            c"coverage meta upsert",
        )?;
        sha = meta.checkout.filter(|s| !s.is_empty())
    } else {
        run(
            db,
            sql::META_DELETE,
            [p],
            c"coverage meta delete prepare",
            c"coverage meta delete",
        )?;
    }
    let sql = if sha.is_some() {
        sql::CHECKOUT_WRITE
    } else {
        sql::CHECKOUT_DELETE
    };
    run(
        db,
        sql,
        params_from_iter(std::iter::once(p).chain(sha.map(Param::Text))),
        c"index checkout write prepare",
        c"index checkout write",
    )
}
pub fn replace<'a>(
    db: &Connection,
    project: &[u8],
    rows: impl Iterator<Item = Row<&'a [u8]>>,
    meta: Option<Meta<&[u8]>>,
    now: &[u8],
    writer: &mut impl Writer,
) -> Result<()> {
    db.execute_batch("BEGIN;").map_err(|_| c"exec")?;
    let p = Param::Text(project);
    let mut elapsed = [0; 5];
    let mut bytes = 0;
    let mut start = Instant::now();
    let mut mark = |i: usize| {
        elapsed[i] = start.elapsed().as_millis();
        start = Instant::now();
    };
    let write = || {
        for sql in [sql::CLEAR_CANDIDATES, sql::CLEAR_ROWS] {
            run(db, sql, [p], c"coverage delete prepare", c"coverage delete")?;
        }
        mark(0);
        let mut stmt = db
            .prepare(sql::INSERT)
            .map_err(|_| c"coverage insert prepare")?;
        for [path, kind, detail] in rows {
            bytes += detail.len();
            stmt.execute([
                p,
                Param::Text(path),
                Param::Text(kind),
                Param::Text(detail),
            ])
            .map_err(|_| c"coverage insert")?;
        }
        drop(stmt);
        mark(1);
        run(
            db,
            sql::PRUNE,
            [p],
            c"coverage prune prepare",
            c"coverage prune",
        )?;
        mark(2);
        run(
            db,
            sql::INDEX_CANDIDATES,
            [p],
            c"unresolved candidate index prepare",
            c"unresolved candidate index",
        )?;
        metadata_write(db, p, meta, now)?;
        shadow::rebuild(db, project, writer)
    };
    if let Err(op) = write() {
        writer.report(op);
        let _ = db.execute_batch("ROLLBACK;");
        return Err(c"");
    }
    mark(3);
    let rc = db.execute_batch("COMMIT;").map_err(|_| c"exec");
    mark(4);
    writer.timing(elapsed, bytes);
    rc
}
