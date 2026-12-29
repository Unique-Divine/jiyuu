//! The legacy boolean check tolerates a missing root column. The verdict
//! check additionally distinguishes lock contention from structural damage.
use rusqlite::{Connection, Error, ffi::*};
pub const TRANSIENT: i32 = 2;
const CORRUPT: i32 = 1;
pub const QUICK: &str = "PRAGMA quick_check(1);";
pub fn code(e: &Error) -> i32 {
    match e {
        Error::SqliteFailure(err, _) => err.extended_code,
        _ => SQLITE_ERROR,
    }
}
fn classify(e: Error) -> i32 {
    match code(&e) {
        SQLITE_BUSY | SQLITE_LOCKED | SQLITE_IOERR_LOCK
        | SQLITE_IOERR_BLOCKED => TRANSIENT,
        _ => CORRUPT,
    }
}
pub fn integrity(db: &Connection, strict: bool, deep: bool) -> Result<(), i32> {
    let mut stmt = db
        .prepare("SELECT count(*) FROM projects;")
        .map_err(classify)?;
    match stmt.query_row([], |r| r.get::<_, i64>(0)) {
        Ok(n) if n as i32 > 5 => {
            eprintln!(
                "ERROR store.corrupt table=projects rows={} (expected 1)",
                n as i32
            );
            return Err(CORRUPT);
        }
        Err(e) if strict => return Err(classify(e)),
        _ => {}
    }
    drop(stmt);
    match db.prepare(concat!(
        "SELECT root_path FROM projects WHERE root_path != '' ",
        "AND NOT (substr(root_path, 1, 1) = '/' ",
        "OR (substr(root_path, 1, 1) BETWEEN 'A' AND 'Z') ",
        "OR (substr(root_path, 1, 1) BETWEEN 'a' AND 'z')) LIMIT 1;"
    )) {
        Ok(mut stmt) => {
            if let Ok(path) =
                stmt.query_row([], |r| crate::store_node_reads::string(r, 0))
            {
                eprintln!(
                    "ERROR store.corrupt table=projects bad_root_path={}",
                    path.as_deref().unwrap_or(c"(null)").to_string_lossy()
                );
                return Err(CORRUPT);
            }
        }
        Err(e) if strict => return Err(classify(e)),
        _ => {}
    }
    if deep {
        let result = db
            .query_row(QUICK, [], |r| r.get::<_, String>(0))
            .map_err(classify)?;
        if result != "ok" {
            eprintln!("ERROR store.corrupt quick_check={result}");
            return Err(CORRUPT);
        }
    }
    Ok(())
}
pub fn quick(db: &Connection) -> Result<(), i32> {
    let classify = |e: Error| match code(&e) & 255 {
        SQLITE_BUSY | SQLITE_LOCKED | SQLITE_READONLY | SQLITE_CANTOPEN
        | SQLITE_IOERR => -1,
        _ => -2,
    };
    let mut stmt = db.prepare(QUICK).map_err(classify)?;
    let text = stmt
        .query_row([], |r| r.get::<_, String>(0))
        .map_err(classify)?;
    if text != "ok" || stmt.finalize().is_err() {
        return Err(-2);
    }
    integrity(db, false, false).map_err(|_| -2)
}
pub fn delete_mode(db: &Connection) -> Result<(), &'static std::ffi::CStr> {
    let mut stmt = db
        .prepare("PRAGMA journal_mode = DELETE;")
        .map_err(|_| c"seal journal_mode prepare")?;
    let mut rows = stmt.raw_query();
    let step = c"seal journal_mode step";
    let mode = rows
        .next()
        .map_err(|_| step)?
        .ok_or(step)?
        .get::<_, String>(0)
        .unwrap_or_default();
    if !matches!(rows.next(), Ok(None)) {
        return Err(c"seal journal_mode completion");
    }
    drop(rows);
    stmt.finalize().map_err(|_| c"seal journal_mode finalize")?;
    if !mode.eq_ignore_ascii_case("delete") {
        return Err(c"seal journal_mode did not enter delete mode");
    }
    Ok(())
}
