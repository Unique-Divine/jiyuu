use crate::{store_node_reads::string, store_param::Param};
use rusqlite::{Connection, Row};
use std::ffi::{CStr, CString};

pub type Project = [Option<CString>; 3];
fn project(row: &Row<'_>) -> rusqlite::Result<Project> {
    Ok([string(row, 0)?, string(row, 1)?, string(row, 2)?])
}
pub fn get(db: &Connection, name: Param) -> rusqlite::Result<Option<Project>> {
    let mut stmt = db.prepare_cached(
        "SELECT name, indexed_at, root_path FROM projects WHERE name = ?1;",
    )?;
    Ok(stmt.query_row([name], project).ok())
}
pub fn list(db: &Connection) -> Result<Vec<Project>, &'static CStr> {
    db.prepare_cached(
        "SELECT name, indexed_at, root_path FROM projects ORDER BY name;",
    )
    .map_err(|_| c"prepare")?
    .query_map([], project)
    .and_then(|rows| rows.collect())
    .map_err(|_| c"row scan aborted")
}
pub fn upsert(
    db: &Connection,
    name: Param,
    root: Param,
    now: Param,
    advance: impl FnOnce() -> bool,
    report: impl FnOnce(&CStr),
) -> Result<(), Option<&'static CStr>> {
    const RELEASE: &str = "RELEASE cbm_upsert_project;";
    db.execute_batch("SAVEPOINT cbm_upsert_project;")
        .map_err(|_| Some(c"exec"))?;
    let result = (|| {
        db.prepare_cached(concat!(
            "INSERT INTO projects (name, indexed_at, root_path) VALUES (?1, ?2, ?3) ",
            "ON CONFLICT(name) DO UPDATE SET indexed_at=?2, root_path=?3;"
        ))
        .map_err(|_| Some(c"prepare"))?
        .execute([name, now, root])
        .map_err(|_| Some(c"upsert_project"))?;
        if !advance() {
            return Err(None);
        }
        db.execute_batch(RELEASE).map_err(|_| Some(c"exec"))
    })();
    if let Err(op) = result {
        // A rollback overwrites sqlite3_errmsg. Copy the original error first.
        if let Some(op) = op {
            report(op);
        }
        let _ = db.execute_batch("ROLLBACK TO cbm_upsert_project;");
        let _ = db.execute_batch(RELEASE);
        return Err(None);
    }
    result
}

pub fn delete(
    db: &Connection,
    name: Param,
    links: impl FnOnce() -> i32,
    report: impl FnOnce(&CStr),
) -> Result<(), Option<&'static CStr>> {
    db.execute_batch("BEGIN;").map_err(|_| Some(c"exec"))?;
    let result = (|| {
        match links() {
            n if n < 0 => return Err(None),
            0 => {}
            _ => {
                db.prepare(
                    "DELETE FROM doc_link_unresolved WHERE project = ?1;",
                )
                .map_err(|_| Some(c"delete project doc_links prepare"))?
                .execute([name])
                .map_err(|_| Some(c"delete project doc_links"))?;
            }
        }
        for sql in [
            "DELETE FROM index_coverage WHERE project = ?1;",
            "DELETE FROM index_coverage_meta WHERE project = ?1;",
            "DELETE FROM index_checkout WHERE project = ?1;",
            "DELETE FROM projects WHERE name = ?1 || '::missed';",
        ] {
            db.prepare(sql)
                .map_err(|_| Some(c"delete project coverage prepare"))?
                .execute([name])
                .map_err(|_| Some(c"delete project coverage"))?;
        }
        db.prepare_cached("DELETE FROM projects WHERE name = ?1;")
            .map_err(|_| Some(c"prepare"))?
            .execute([name])
            .map_err(|_| Some(c"delete_project"))?;
        Ok(())
    })();
    if let Err(op) = result {
        // A rollback overwrites sqlite3_errmsg. Copy the original error first.
        if let Some(op) = op {
            report(op);
        }
        let _ = db.execute_batch("ROLLBACK;");
        return Err(None);
    }
    db.execute_batch("COMMIT;").map_err(|_| Some(c"exec"))
}
