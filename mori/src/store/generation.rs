//! Legacy stores have no generation table. Once seeded, both keys must
//! be present and canonical for a snapshot to have a usable identity.
use crate::{store_node_reads::string, store_param::Param};
use rusqlite::{Connection, OptionalExtension, types::ValueRef};
use std::ffi::CString;
type Result<T> = std::result::Result<T, String>;
fn sql(op: &str) -> impl FnOnce(rusqlite::Error) -> String + '_ {
    move |e| match e {
        rusqlite::Error::SqliteFailure(_, Some(msg)) => format!("{op}: {msg}"),
        other => format!("{op}: {other}"),
    }
}
fn read(db: &Connection) -> Result<Option<(String, u64)>> {
    let kind=db.prepare("SELECT type FROM sqlite_schema WHERE name='store_meta' AND type IN ('table','view') LIMIT 1;")
 .map_err(sql("store generation schema probe prepare"))?.query_row([],|r|r.get::<_,String>(0)).optional().map_err(sql("store generation schema probe"))?;
    match kind.as_deref() {
        None => return Ok(None),
        Some("table") => {}
        _ => return Err("store generation metadata is not a table".into()),
    }
    let mut stmt=db.prepare("SELECT k, v, typeof(v) FROM store_meta WHERE k IN ('db_uid','mutation_gen') ORDER BY k;").map_err(sql("store generation metadata prepare"))?;
    let scan = "store generation metadata scan";
    let mut rows = stmt.query([]).map_err(sql(scan))?;
    let (mut uid, mut counter) = (None, None);
    let malformed = "store generation metadata is malformed";
    while let Some(row) = rows.next().map_err(sql(scan))? {
        let ValueRef::Text(value) = row.get_ref(1).map_err(sql(scan))? else {
            return Err("store generation metadata has a non-text value".into());
        };
        let key = row
            .get_ref(0)
            .map_err(sql(scan))?
            .as_bytes()
            .map_err(|_| malformed)?;
        if key.contains(&0) || value.contains(&0) {
            return Err(
                "store generation metadata contains an embedded NUL".into()
            );
        }
        let v = std::str::from_utf8(value).map_err(|_| malformed)?;
        match key {
            b"db_uid"
                if uid.is_none()
                    && v.len() == 16
                    && v.bytes().all(|b| {
                        b.is_ascii_digit() || matches!(b, b'a'..=b'f')
                    }) =>
            {
                uid = Some(v.to_owned())
            }
            b"mutation_gen"
                if counter.is_none()
                    && v.bytes().all(|b| b.is_ascii_digit())
                    && (v == "0" || !v.starts_with('0')) =>
            {
                counter = Some(v.parse::<u64>().map_err(|_| malformed)?)
            }
            _ => return Err(malformed.into()),
        }
    }
    Ok(Some(
        uid.zip(counter)
            .ok_or("store generation metadata is incomplete")?,
    ))
}
pub fn token(db: &Connection) -> Result<String> {
    Ok(read(db)?
        .map_or_else(|| "legacy".to_string(), |(uid, n)| format!("u{uid}g{n}")))
}
fn savepoint(
    db: &Connection,
    name: &str,
    work: impl FnOnce() -> Result<()>,
) -> Result<()> {
    db.execute_batch(&format!("SAVEPOINT {name};"))
        .map_err(sql("exec"))?;
    let release = format!("RELEASE {name};");
    let result =
        work().and_then(|_| db.execute_batch(&release).map_err(sql("exec")));
    if result.is_err() {
        let _ = db.execute_batch(&format!("ROLLBACK TO {name};"));
        let _ = db.execute_batch(&release);
    }
    result
}
pub fn advance(db: &Connection) -> Result<()> {
    savepoint(db, "cbm_generation_advance", || {
        let (_, counter) = match read(db)? {
            Some(pair) => pair,
            None => {
                db.execute_batch(concat!("CREATE TABLE store_meta (k TEXT PRIMARY KEY, v TEXT NOT NULL);",
 "INSERT INTO store_meta VALUES('db_uid', lower(hex(randomblob(8))));",
 "INSERT INTO store_meta VALUES('mutation_gen','0');")).map_err(sql("store generation metadata create"))?;
                read(db)?
                    .ok_or("store generation metadata create did not persist")?
            }
        };
        let next = counter
            .checked_add(1)
            .ok_or("store generation mutation counter overflow")?;
        let n = db
            .prepare(
                "UPDATE store_meta SET v=?1 WHERE k='mutation_gen' AND v=?2;",
            )
            .map_err(sql("store generation advance prepare"))?
            .execute([next.to_string(), counter.to_string()])
            .map_err(sql("store generation advance"))?;
        if n != 1 {
            return Err(
                "store generation advance changed an unexpected row count"
                    .into(),
            );
        }
        Ok(())
    })
}
pub fn put(db: &Connection, key: Param, value: Param) -> Result<()> {
    savepoint(db, "cbm_meta_put", || {
        if read(db)?.is_none() {
            advance(db)?;
        }
        db.prepare("INSERT OR REPLACE INTO store_meta (k, v) VALUES (?1, ?2);")
            .map_err(sql("store_meta put prepare"))?
            .execute([key, value])
            .map_err(sql("store_meta put"))?;
        Ok(())
    })
}
pub fn get(db: &Connection, key: Param) -> rusqlite::Result<Option<CString>> {
    let Ok(mut stmt) = db.prepare("SELECT v FROM store_meta WHERE k = ?1;")
    else {
        return Ok(None);
    };
    stmt.query_row([key], |r| Ok(string(r, 0)?.unwrap_or_default()))
        .optional()
}
