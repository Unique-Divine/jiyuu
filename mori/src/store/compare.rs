//! Merge two ordered cursors. Only the current identity on each side is live.
use super::store_param::Param;
use rusqlite::{Connection, Error, ErrorCode, Rows, Statement};
use std::cmp::Ordering;
use std::ffi::{CStr, CString};

pub(super) type Result<T> = std::result::Result<T, i32>;
pub(super) struct Input<'a> {
    pub db: &'a Connection,
    pub project: &'a CStr,
    pub report: &'a dyn Fn(&CStr, bool),
    pub fail_bind: fn() -> bool,
}

fn status(e: &Error) -> i32 {
    if e.sqlite_error_code() == Some(ErrorCode::OperationInterrupted) {
        -3
    } else {
        -1
    }
}

impl Input<'_> {
    fn prepare(
        &self,
        sql: &str,
        prepare: &CStr,
        bind: &CStr,
    ) -> Result<Statement<'_>> {
        let mut stmt = self.db.prepare(sql).map_err(|_| {
            (self.report)(prepare, true);
            -1
        })?;
        if (self.fail_bind)()
            || stmt
                .raw_bind_parameter(1, Param::Text(self.project.to_bytes()))
                .is_err()
        {
            (self.report)(bind, false);
            return Err(-1);
        }
        Ok(stmt)
    }
    pub fn count(&self, sql: &str) -> Result<i64> {
        let mut stmt = self.prepare(
            sql,
            c"compare count prepare",
            c"compare count bind failed",
        )?;
        let mut rows = stmt.raw_query();
        let row = rows
            .next()
            .map_err(|e| {
                (self.report)(c"compare count", true);
                status(&e)
            })?
            .ok_or(-1)?;
        let total = row.get(0).map_err(|_| -1)?;
        if rows
            .next()
            .map_err(|e| {
                (self.report)(c"compare count finish", true);
                status(&e)
            })?
            .is_some()
        {
            return Err(-1);
        }
        Ok(total)
    }

    fn cursor(&self, edges: bool) -> Result<Statement<'_>> {
        if edges {
            self.prepare(
                EDGES,
                c"compare edge prepare",
                c"compare edge bind failed",
            )
        } else {
            self.prepare(
                NODES,
                c"compare node prepare",
                c"compare node bind failed",
            )
        }
    }

    fn step(
        &self,
        rows: &mut Rows<'_>,
        edges: bool,
    ) -> Result<Option<Vec<CString>>> {
        let row = rows.next().map_err(|e| {
            (self.report)(
                if edges {
                    c"compare edge scan"
                } else {
                    c"compare node scan"
                },
                true,
            );
            status(&e)
        })?;
        let Some(row) = row else {
            return Ok(None);
        };
        let mut values = Vec::with_capacity(if edges { 8 } else { 3 });
        for i in 0..if edges { 8 } else { 3 } {
            let bytes = row
                .get_ref(i)
                .map_err(|_| -1)?
                .as_bytes_or_null()
                .map_err(|_| -1)?
                .unwrap_or_default();
            values.push(
                CString::new(
                    bytes.split(|b| *b == 0).next().unwrap_or_default(),
                )
                .map_err(|_| -1)?,
            );
        }
        Ok(Some(values))
    }
}

pub(super) fn merge(
    base: &Input<'_>,
    target: &Input<'_>,
    edges: bool,
    cancelled: impl Fn() -> bool,
    emit: impl Fn(bool, &[CString]) -> bool,
) -> Result<(u64, u64)> {
    let mut a = base.cursor(edges)?;
    let mut left = a.raw_query();
    let mut l = base.step(&mut left, edges)?;
    let mut b = target.cursor(edges)?;
    let mut right = b.raw_query();
    let mut r = target.step(&mut right, edges)?;
    let (mut added, mut removed, mut merged) = (0, 0, 0u64);
    while l.is_some() || r.is_some() {
        if merged % 256 == 0 && cancelled() {
            return Err(-3);
        }
        merged += 1;
        let order = match (&l, &r) {
            (Some(l), Some(r)) => l.cmp(r),
            (Some(_), None) => Ordering::Less,
            _ => Ordering::Greater,
        };
        if order != Ordering::Equal {
            let new = order == Ordering::Greater;
            let row = if new {
                added += 1;
                &r
            } else {
                removed += 1;
                &l
            };
            if !emit(new, row.as_deref().ok_or(-1)?) {
                return Err(-5);
            }
        }
        if order != Ordering::Greater {
            l = base.step(&mut left, edges)?;
        }
        if order != Ordering::Less {
            r = target.step(&mut right, edges)?;
        }
    }
    Ok((added, removed))
}
const NODES: &str = r#"SELECT qualified_name,label,replace(coalesce(file_path,''),'\','/') FROM nodes WHERE project=?1 ORDER BY qualified_name COLLATE BINARY,label COLLATE BINARY,replace(coalesce(file_path,''),'\','/') COLLATE BINARY;"#;
const EDGES: &str = r#"SELECT sn.qualified_name,sn.label,replace(coalesce(sn.file_path,''),'\','/'),tn.qualified_name,tn.label,replace(coalesce(tn.file_path,''),'\','/'),e.type,coalesce(e.local_name_gen,'') FROM edges e JOIN nodes sn ON sn.id=e.source_id JOIN nodes tn ON tn.id=e.target_id WHERE e.project=?1 ORDER BY sn.qualified_name COLLATE BINARY,sn.label COLLATE BINARY,replace(coalesce(sn.file_path,''),'\','/') COLLATE BINARY,tn.qualified_name COLLATE BINARY,tn.label COLLATE BINARY,replace(coalesce(tn.file_path,''),'\','/') COLLATE BINARY,e.type COLLATE BINARY,coalesce(e.local_name_gen,'') COLLATE BINARY;"#;
