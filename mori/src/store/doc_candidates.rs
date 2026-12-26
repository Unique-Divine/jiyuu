//! Ranked document links. The direction determines the final SQL tie breaker.
use crate::{store_node_reads::string, store_param::Param};
use rusqlite::{Connection, params};
use std::ffi::{CStr, CString};

const DDL: &str = concat!(
    "CREATE TABLE IF NOT EXISTS doc_link_candidates (",
    "  project TEXT NOT NULL,",
    "  section_qn TEXT NOT NULL,",
    "  target_qn TEXT NOT NULL,",
    "  rank INTEGER NOT NULL,",
    "  score REAL NOT NULL,",
    "  p REAL NOT NULL,",
    "  evidence TEXT NOT NULL DEFAULT ''",
    ");",
    "CREATE INDEX IF NOT EXISTS idx_doc_link_candidates_section ",
    "ON doc_link_candidates(project, section_qn);",
    "CREATE INDEX IF NOT EXISTS idx_doc_link_candidates_target ",
    "ON doc_link_candidates(project, target_qn);"
);
pub struct Candidate<T> {
    pub section: T,
    pub target: T,
    pub rank: i32,
    pub score: f64,
    pub p: f64,
    pub evidence: T,
}
pub fn replace<'a>(
    db: &Connection,
    project: Param,
    rows: impl Iterator<Item = Candidate<&'a [u8]>>,
) -> Result<(), Option<&'static CStr>> {
    db.execute_batch(DDL)
        .and_then(|_| db.execute_batch("BEGIN;"))
        .map_err(|_| None)?;
    let write = || -> rusqlite::Result<()> {
        let mut del =
            db.prepare("DELETE FROM doc_link_candidates WHERE project = ?1;")?;
        let mut ins = db.prepare("INSERT INTO doc_link_candidates (project, section_qn, target_qn, rank, score, p, evidence) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);")?;
        del.execute([project])?;
        for row in rows {
            ins.execute(params![
                project,
                Param::Text(row.section),
                Param::Text(row.target),
                row.rank,
                row.score,
                row.p,
                Param::Text(row.evidence)
            ])?;
        }
        Ok(())
    };
    if write().is_err() {
        return Err(Some(c"doc_candidates replace"));
    }
    db.execute_batch("COMMIT;").map_err(|_| None)
}
pub enum Query {
    Section,
    Target,
    Path,
}
impl Query {
    fn sql(&self) -> &'static str {
        match self {
            Self::Section => concat!(
                "SELECT section_qn, target_qn, rank, score, p, evidence FROM ",
                "doc_link_candidates WHERE project=?1 AND section_qn=?2 ",
                "ORDER BY p DESC, score DESC, target_qn LIMIT ?3;"
            ),
            Self::Target => concat!(
                "SELECT section_qn, target_qn, rank, score, p, evidence FROM ",
                "doc_link_candidates WHERE project=?1 AND target_qn=?2 ",
                "ORDER BY p DESC, score DESC, section_qn LIMIT ?3;"
            ),
            Self::Path => concat!(
                "SELECT c.section_qn, c.target_qn, c.rank, c.score, c.p, c.evidence ",
                "FROM doc_link_candidates c JOIN nodes n ",
                "ON n.project = c.project AND n.qualified_name = c.target_qn ",
                "WHERE c.project=?1 AND ((n.label='File' AND n.file_path=?2) OR ",
                "(n.label='Folder' AND n.file_path <> '' AND ",
                "substr(?2, 1, length(n.file_path) + 1) = n.file_path || '/')) ",
                "ORDER BY c.p DESC, c.score DESC, c.section_qn LIMIT ?3;"
            ),
        }
    }
    pub fn read(
        &self,
        db: &Connection,
        project: Param,
        key: Param,
        limit: i32,
    ) -> Result<Vec<Candidate<CString>>, Option<&'static CStr>> {
        let exists = db
            .prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='doc_link_candidates' LIMIT 1;")
            .map_err(|_| Some(c"doc_candidates probe"))?
            .exists([])
            .map_err(|_| Some(c"doc_candidates probe step"))?;
        if !exists {
            return Err(None);
        }
        let mut stmt = db
            .prepare(self.sql())
            .map_err(|_| Some(c"doc_candidates get"))?;
        let mut result = Vec::new();
        let mut rows = stmt
            .query(params![project, key, limit])
            .map_err(|_| Some(c"doc_candidates get"))?;
        while let Ok(Some(r)) = rows.next() {
            let text = |i| string(r, i).ok().flatten().unwrap_or_default();
            result.push(Candidate {
                section: text(0),
                target: text(1),
                rank: r.get(2).unwrap_or_default(),
                score: r.get(3).unwrap_or_default(),
                p: r.get(4).unwrap_or_default(),
                evidence: text(5),
            });
        }
        Ok(result)
    }
}
