//! Runtime observations are keyed by qualified name because reindexing changes IDs.
use super::store_param::Param;
use rusqlite::Connection;
use std::ffi::CStr;

pub(super) type Failure = Option<&'static CStr>;
pub(super) type Result<T> = std::result::Result<T, Failure>;

const PAIR: &str = "INSERT INTO observed_calls (project, caller_qn, callee_qn, label, count, first_seen, last_seen) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6) ON CONFLICT(project, caller_qn, callee_qn, label) DO UPDATE SET count = count + excluded.count, last_seen = excluded.last_seen;";
const PATH: &str = "INSERT INTO observed_paths (project, label, path_json, count, first_seen, last_seen) VALUES (?1, ?3, ?2, ?4, ?5, ?5) ON CONFLICT(project, label, path_json) DO UPDATE SET count = count + excluded.count, last_seen = excluded.last_seen;";
const OLDEST: &str = "SELECT label FROM observed_calls WHERE project=?1 GROUP BY label ORDER BY MAX(last_seen) ASC, MIN(rowid) ASC LIMIT 1";
const LOOKUP: &str = "SELECT count, label, last_seen FROM observed_calls WHERE project=?1 AND caller_qn=?2 AND callee_qn=?3 ORDER BY last_seen DESC, rowid DESC";

pub(super) fn upsert(
    db: &Connection,
    project: &[u8],
    key: &[u8],
    callee: Option<&[u8]>,
    label: &[u8],
    count: i64,
    now: impl FnOnce() -> String,
) -> Result<()> {
    let sql = if callee.is_some() { PAIR } else { PATH };
    let mut stmt = db
        .prepare(sql)
        .map_err(|_| Some(c"observed_upsert prepare"))?;
    let args = (
        Param::Text(project),
        Param::Text(key),
        Param::Text(label),
        count.max(1),
        now(),
    );
    let result = match callee {
        Some(qn) => stmt.execute((
            args.0,
            args.1,
            Param::Text(qn),
            args.2,
            args.3,
            args.4,
        )),
        None => stmt.execute(args),
    };
    result.map(|_| ()).map_err(|_| Some(c"observed_upsert"))
}

pub(super) fn total(db: &Connection, project: &[u8]) -> i64 {
    db.query_row(
        "SELECT COUNT(*) FROM observed_calls WHERE project=?1",
        [Param::Text(project)],
        |r| r.get(0),
    )
    .unwrap_or(-1)
}

fn column<'a>(row: &'a rusqlite::Row<'_>, idx: usize) -> &'a [u8] {
    row.get_ref(idx)
        .ok()
        .and_then(|v| v.as_bytes().ok())
        .unwrap_or_default()
        .split(|b| *b == 0)
        .next()
        .unwrap_or_default()
}

pub(super) fn evict(db: &Connection, project: &[u8]) -> Result<Vec<u8>> {
    let project = Param::Text(project);
    // The native eviction key fits in 256 bytes including its terminator.
    let label = db
        .query_row(OLDEST, [project], |r| {
            let bytes = column(r, 0);
            Ok(bytes[..bytes.len().min(255)].to_vec())
        })
        .map_err(|_| None)?;
    for sql in [
        "DELETE FROM observed_calls WHERE project=?1 AND label=?2",
        "DELETE FROM observed_paths WHERE project=?1 AND label=?2",
    ] {
        db.prepare(sql)
            .map_err(|_| None)?
            .execute((project, Param::Text(&label)))
            .map_err(|_| Some(c"observed_evict"))?;
    }
    Ok(label)
}

pub(super) fn lookup(
    db: &Connection,
    project: &[u8],
    caller: &[u8],
    callee: &[u8],
    newest: impl FnOnce(&[u8], &[u8]),
) -> Result<i64> {
    let mut stmt = db.prepare(LOOKUP).map_err(|_| None)?;
    let mut rows = stmt
        .query([project, caller, callee].map(Param::Text))
        .map_err(|_| None)?;
    let mut first = Some(newest);
    let mut total = 0i64;
    // The native lookup returns the accumulated prefix if stepping stops.
    while let Ok(Some(row)) = rows.next() {
        total = total.wrapping_add(row.get::<_, i64>(0).unwrap_or_default());
        if let Some(emit) = first.take() {
            emit(column(row, 1), column(row, 2));
        }
    }
    Ok(total)
}
