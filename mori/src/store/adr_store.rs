//! File stores use an ADR sidecar. The migration marker and copied rows
//! commit together, so an empty, migrated sidecar wins over legacy data.
use crate::store_node_reads::string;
use crate::store_param::Param;
use rusqlite::{Connection, params};
use std::ffi::{CStr, CString};

pub const STRUCTURE:&CStr=c"the stored ADR leaves a code fence open, so its section boundaries are ambiguous and a section write could splice into a code sample; repair it with mode='update'";
pub enum Error {
    Sql(&'static CStr),
    Message(&'static CStr),
    Missing(Option<&'static CStr>),
    TooLong(usize),
    Failed,
}
use Error::*;
type Result<T> = std::result::Result<T, Error>;
pub type Row = [CString; 4];
const TABLE: &str = "SELECT 1 FROM sqlite_master WHERE type='table' AND name='project_summaries' LIMIT 1;";

pub fn migrated(db: &Connection) -> bool {
    db.query_row(
        "SELECT 1 FROM adr_meta WHERE key='migrated' LIMIT 1;",
        [],
        |_| Ok(()),
    )
    .is_ok()
}

fn copy(graph: &Connection, db: &Connection) -> rusqlite::Result<()> {
    if !graph.prepare(TABLE)?.exists([]).unwrap_or(false) {
        return Ok(());
    }
    let mut select=graph.prepare("SELECT project, summary, source_hash, created_at, updated_at FROM project_summaries;")?;
    let mut insert=db.prepare("INSERT OR IGNORE INTO project_summaries (project, summary, source_hash, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5);")?;
    let mut rows = select.query([])?;
    while let Some(row) = rows.next()? {
        let mut values = [Param::Null; 5];
        for (i, v) in values.iter_mut().enumerate() {
            if let Some(b) = row.get_ref(i)?.as_bytes_or_null()? {
                *v =
                    Param::Text(b.split(|c| *c == 0).next().unwrap_or_default());
            }
        }
        insert.execute(values)?;
    }
    Ok(())
}

fn transaction<T>(
    db: &Connection,
    begin: &'static CStr,
    commit: &'static CStr,
    run: impl FnOnce() -> Result<T>,
) -> Result<T> {
    db.execute_batch("BEGIN IMMEDIATE;")
        .map_err(|_| Sql(begin))?;
    let result = run().and_then(|value| {
        db.execute_batch("COMMIT;").map_err(|_| Sql(commit))?;
        Ok(value)
    });
    if result.is_err() {
        let _ = db.execute_batch("ROLLBACK;");
    }
    result
}

pub fn initialize(graph: &Connection, db: &Connection) -> Result<()> {
    let _ = db.execute_batch("PRAGMA journal_mode = WAL;");
    db.execute_batch(concat!(
        "CREATE TABLE IF NOT EXISTS project_summaries (",
        "  project TEXT PRIMARY KEY,",
        "  summary TEXT NOT NULL,",
        "  source_hash TEXT NOT NULL,",
        "  created_at TEXT NOT NULL,",
        "  updated_at TEXT NOT NULL",
        ");",
        "CREATE TABLE IF NOT EXISTS adr_meta (",
        "  key TEXT PRIMARY KEY,",
        "  value TEXT NOT NULL",
        ");"
    ))
    .map_err(|_| Sql(c"adr sidecar schema"))?;
    if migrated(db) {
        return Ok(());
    }
    transaction(db,c"",c"",||{
 if !migrated(db){
 copy(graph,db).map_err(|_|Failed)?;
 db.execute_batch("INSERT OR IGNORE INTO adr_meta (key, value) VALUES ('migrated','1');").map_err(|_|Failed)?;
 }
 Ok(())
 }).map_err(|_|Message(c"adr sidecar legacy migration failed"))
}

pub fn restore(graph: &Connection, db: &Connection) -> Result<()> {
    transaction(db, c"adr restore begin", c"adr restore commit", || {
        copy(graph, db).map_err(|_| Message(c"adr restore copy failed"))
    })
}

pub fn read(db: &Connection, project: Param) -> Result<Row> {
    if !db
        .prepare(TABLE)
        .map_err(|_| Sql(c"adr_get table probe"))?
        .exists([])
        .map_err(|_| Sql(c"adr_get table probe step"))?
    {
        return Err(Missing(None));
    }
    let mut stmt=db.prepare("SELECT project, summary, created_at, updated_at FROM project_summaries WHERE project=?1").map_err(|_|Sql(c"adr_get"))?;
    let mut rows = stmt.query([project]).map_err(|_| Sql(c"adr_get bind"))?;
    let row = rows
        .next()
        .map_err(|_| Sql(c"adr_get step"))?
        .ok_or(Missing(Some(c"no ADR found")))?;
    let field = |i| {
        string(row, i)
            .ok()
            .flatten()
            .ok_or(Message(c"adr_get: failed to copy complete ADR"))
    };
    let result = [field(0)?, field(1)?, field(2)?, field(3)?];
    drop(rows);
    stmt.finalize().map_err(|_| Sql(c"adr_get finalize"))?;
    Ok(result)
}

pub fn save(
    db: &Connection,
    project: Param,
    content: Param,
    now: &[u8],
) -> Result<()> {
    db.prepare(concat!("INSERT INTO project_summaries (project, summary, source_hash, created_at, updated_at) ",
 "VALUES (?1, ?2, '', ?3, ?4) ",
 "ON CONFLICT(project) DO UPDATE SET summary=excluded.summary, ",
 "updated_at=excluded.updated_at")).map_err(|_|Sql(c"adr_store"))?
 .execute(params![project,content,Param::Text(now),Param::Text(now)]).map_err(|_|Failed)?;
    Ok(())
}
pub fn delete(db: &Connection, project: Param) -> Result<()> {
    let n = db
        .prepare("DELETE FROM project_summaries WHERE project=?1")
        .map_err(|_| Sql(c"adr_delete"))?
        .execute([project])
        .map_err(|_| Failed)?;
    if n == 0 {
        return Err(Missing(Some(c"no ADR found")));
    }
    Ok(())
}

pub fn update<'a, T>(
    db: &Connection,
    project: Param,
    changes: impl Iterator<Item = Option<(&'a [u8], &'a [u8])>>,
    now: impl FnOnce() -> CString,
    copy: impl FnOnce(Row) -> Result<T>,
) -> Result<T> {
    use crate::store_adr::{headings, splice};
    transaction(db, c"adr_update begin", c"adr_update commit", || {
        let [_, content, _, _] = read(db, project).map_err(|err| match err {
            Missing(_) => Missing(Some(c"no existing ADR to update")),
            _ => Message(c"no existing ADR to update"),
        })?;
        let mut merged = content.into_bytes();
        headings(&merged).ok_or(Message(STRUCTURE))?;
        for change in changes {
            merged = change
                .and_then(|(name, body)| splice(&merged, name, body))
                .ok_or(Message(c"failed to splice ADR section"))?;
        }
        if merged.len() > 8000 {
            return Err(TooLong(merged.len()));
        }
        save(db, project, Param::Text(&merged), now().as_bytes())?;
        copy(read(db, project)?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_result_copy_rolls_back_the_update() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE project_summaries(project TEXT PRIMARY KEY,summary TEXT,source_hash TEXT,created_at TEXT,updated_at TEXT);").unwrap();
        let key = Param::Text(b"p");
        let doc = b"## A\nold";
        assert!(save(&db, key, Param::Text(doc), b"before").is_ok());
        let changes = [Some((b"A".as_slice(), b"new".as_slice()))];
        let result = update(
            &db,
            key,
            changes.into_iter(),
            || c"after".to_owned(),
            |_| Err::<(), _>(Failed),
        );
        assert!(matches!(result, Err(Failed)));
        let row = read(&db, key).ok().expect("original row");
        assert_eq!(row[1].as_bytes(), doc);
        assert_eq!(row[3].as_bytes(), b"before");
        assert!(db.is_autocommit());
    }
}
