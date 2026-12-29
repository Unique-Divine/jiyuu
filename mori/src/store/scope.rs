//! Scoped reads pin a snapshot before returning. The first failure wins,
//! except failed cleanup always tells the caller to discard the handle.
use rusqlite::Connection;
pub const ERROR: i32 = -1;
pub const CANCELLED: i32 = -3;
pub const DISCARD: i32 = -6;

pub fn pragma(db: &Connection, sql: &str) -> Option<i32> {
    let mut stmt = db.prepare(sql).ok()?;
    let mut rows = stmt.query([]).ok()?;
    let value = rows.next().ok()??.get(0).ok()?;
    rows.next().ok()?.is_none().then_some(value)
}
pub fn pin(db: &Connection) -> bool {
    let Ok(mut stmt) = db.prepare("SELECT id FROM main.nodes LIMIT 1;") else {
        return false;
    };
    let ok = stmt.raw_query().next().is_ok();
    stmt.finalize().is_ok() && ok
}
