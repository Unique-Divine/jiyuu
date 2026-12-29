//! Node reads keep the native SQL byte-for-byte. A paged scan is permitted
//! only when the expected index is the entire eager query plan.
use crate::{store_node_reads::Node, store_param::Param};
use rusqlite::{Connection, params, params_from_iter, types::ValueRef};
use std::ffi::CStr;

pub type Result<T> = std::result::Result<T, &'static CStr>;
macro_rules! select {
    ($tail:literal) => {
        concat!("SELECT id, project, label, name, qualified_name, file_path, start_line, end_line, properties FROM nodes ", $tail)
    };
}
pub const BY_ID: &str = select!("WHERE id = ?1;");
pub const BY_QN: &str = select!("WHERE project = ?1 AND qualified_name = ?2;");
pub const ANY_QN: &str = select!("WHERE qualified_name = ?1 LIMIT 1;");
pub const ALL: &str = select!("WHERE project = ?1;");
pub const NAME: &str = select!("WHERE project = ?1 AND name = ?2;");
pub const LABEL: &str = select!("WHERE project = ?1 AND label = ?2;");
pub const FILE: &str = select!("WHERE project = ?1 AND file_path = ?2;");
pub const COUNT: &str = "SELECT COUNT(*) FROM nodes WHERE project = ?1;";

pub fn upsert(db: &Connection, args: [Param; 8]) -> Result<i64> {
    db.prepare_cached(concat!(
        "INSERT INTO nodes (project, label, name, qualified_name, file_path, ",
        "start_line, end_line, properties) ",
        "VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) ",
        "ON CONFLICT(project, qualified_name) DO UPDATE SET ",
        "label=?2, name=?3, file_path=?5, start_line=?6, end_line=?7, properties=?8 ",
        "RETURNING id;"
    ))
    .map_err(|_| c"prepare")?
    .query_row(args, |r| r.get(0))
    .map_err(|_| c"upsert_node")
}
pub fn find(db: &Connection, sql: &str, args: &[Param]) -> Result<Option<Node>> {
    let mut stmt = db.prepare_cached(sql).map_err(|_| c"prepare")?;
    Ok(stmt
        .query_row(params_from_iter(args), |row| Node::read(db, row))
        .ok())
}
pub fn list(db: &Connection, sql: &str, args: &[Param]) -> Result<Vec<Node>> {
    db.prepare_cached(sql)
        .map_err(|_| c"prepare")?
        .query_map(params_from_iter(args), |row| Node::read(db, row))
        .and_then(|rows| rows.collect())
        .map_err(|_| c"row scan aborted")
}
pub fn count(db: &Connection, sql: &str, args: &[Param]) -> Result<i32> {
    Ok(db
        .prepare_cached(sql)
        .map_err(|_| c"prepare")?
        .query_row(params_from_iter(args), |r| r.get::<_, i64>(0))
        .map_or(-1, |n| n as i32))
}
pub fn delete(
    db: &Connection,
    sql: &str,
    args: &[Param],
    op: &'static CStr,
) -> Result<()> {
    db.prepare_cached(sql)
        .map_err(|_| c"prepare")?
        .execute(params_from_iter(args))
        .map_err(|_| op)?;
    Ok(())
}

fn plan_matches(db: &Connection, label: bool) -> rusqlite::Result<bool> {
    let (sql, plan) = if label {
        (
            LABEL,
            "SEARCH nodes USING INDEX idx_nodes_label (project=? AND label=?)",
        )
    } else {
        (ALL, "SEARCH nodes USING INDEX idx_nodes_file (project=?)")
    };
    let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
    let mut rows = stmt.raw_query();
    let Some(row) = rows.next()? else {
        return Ok(false);
    };
    Ok(row.get_ref(3)?.as_bytes()? == plan.as_bytes() && rows.next()?.is_none())
}

#[derive(Clone, Copy)]
enum Phase {
    Label,
    Null,
    First,
    Same,
    After,
    Done,
}
impl Phase {
    fn sql(self) -> &'static str {
        match self {
            Self::Label => select!(
                "WHERE project = ?1 AND label = ?2 AND id >= ?3 ORDER BY id LIMIT ?4;"
            ),
            Self::Null => select!(
                "WHERE project = ?1 AND file_path IS NULL AND id >= ?2 ORDER BY id LIMIT ?3;"
            ),
            Self::First => select!(
                "WHERE project = ?1 AND file_path IS NOT NULL ORDER BY file_path, id LIMIT ?2;"
            ),
            Self::Same => select!(
                "WHERE project = ?1 AND file_path = ?2 AND id > ?3 ORDER BY id LIMIT ?4;"
            ),
            Self::After => select!(
                "WHERE project = ?1 AND file_path > ?2 ORDER BY file_path, id LIMIT ?3;"
            ),
            Self::Done => unreachable!(),
        }
    }
    fn finish(self) -> Self {
        match self {
            Self::Null => Self::First,
            Self::Same => Self::After,
            _ => Self::Done,
        }
    }
}
pub struct Scan {
    project: Option<Vec<u8>>,
    label: Option<Vec<u8>>,
    phase: Phase,
    last_id: Option<i64>,
    // Preserve both the exact bytes (including embedded NULs) and the
    // SQLite storage class across the file boundary.
    file: Vec<u8>,
    blob: bool,
    eager: Option<Result<std::vec::IntoIter<Node>>>,
}
fn text(p: Option<&[u8]>) -> Param<'_> {
    p.map_or(Param::Null, Param::Text)
}
impl Scan {
    pub fn open(
        db: &Connection,
        project: Option<&[u8]>,
        label: Option<&[u8]>,
        before_eager: impl FnOnce(),
    ) -> Self {
        let eager =
            (!plan_matches(db, label.is_some()).unwrap_or(false)).then(|| {
                before_eager();
                let p = text(project);
                if let Some(label) = label {
                    list(db, LABEL, &[p, Param::Text(label)])
                } else {
                    list(db, ALL, &[p])
                }
                .map(Vec::into_iter)
            });
        Self {
            project: project.map(<[u8]>::to_vec),
            label: label.map(<[u8]>::to_vec),
            phase: if label.is_some() {
                Phase::Label
            } else {
                Phase::Null
            },
            last_id: None,
            file: Vec::new(),
            blob: false,
            eager,
        }
    }
    pub fn paged(&self) -> bool {
        self.eager.is_none()
    }
    pub fn next(
        &mut self,
        db: &Connection,
        max: usize,
        mut before_page: impl FnMut() -> Result<()>,
    ) -> Result<Vec<Node>> {
        if let Some(eager) = &mut self.eager {
            return match eager {
                Ok(rows) => Ok(rows.take(max).collect()),
                Err(op) => {
                    let op = *op;
                    *eager = Ok(Vec::new().into_iter());
                    Err(op)
                }
            };
        }
        let mut out = Vec::new();
        while out.len() < max && !matches!(self.phase, Phase::Done) {
            if let Err(op) =
                self.page(db, max - out.len(), &mut out, &mut before_page)
            {
                self.phase = Phase::Done;
                return Err(op);
            }
        }
        Ok(out)
    }
    fn page(
        &mut self,
        db: &Connection,
        max: usize,
        out: &mut Vec<Node>,
        before_page: &mut impl FnMut() -> Result<()>,
    ) -> Result<()> {
        if matches!(self.phase, Phase::Null | Phase::Label | Phase::Same)
            && self.last_id == Some(i64::MAX)
        {
            self.phase = self.phase.finish();
            return Ok(());
        }
        before_page()?;
        let mut stmt = db
            .prepare_cached(self.phase.sql())
            .map_err(|_| c"node scan prepare")?;
        let p = text(self.project.as_deref());
        let file = if self.blob {
            Param::Blob(&self.file)
        } else {
            Param::Text(&self.file)
        };
        let limit = max as i64;
        let first = self.last_id.map_or(i64::MIN, |id| id.saturating_add(1));
        let mut rows = match self.phase {
            Phase::Label => {
                stmt.query(params![p, text(self.label.as_deref()), first, limit])
            }
            Phase::Null => stmt.query(params![p, first, limit]),
            Phase::First => stmt.query(params![p, limit]),
            Phase::Same => stmt.query(params![p, file, self.last_id, limit]),
            Phase::After => stmt.query(params![p, file, limit]),
            Phase::Done => return Ok(()),
        }
        .map_err(|_| c"node scan aborted")?;
        for i in 1..=max {
            let Some(row) = rows.next().map_err(|_| c"node scan aborted")?
            else {
                self.phase = self.phase.finish();
                return Ok(());
            };
            let node = Node::read(db, row).map_err(|_| c"node scan aborted")?;
            if i == max {
                self.last_id = Some(node.id);
                if matches!(self.phase, Phase::First | Phase::After) {
                    let key =
                        row.get_ref(5).map_err(|_| c"node scan aborted")?;
                    self.blob = matches!(key, ValueRef::Blob(_));
                    self.file = key
                        .as_bytes()
                        .map_err(|_| c"node scan aborted")?
                        .to_vec();
                    self.phase = Phase::Same;
                }
            }
            out.push(node);
        }
        Ok(())
    }
}
