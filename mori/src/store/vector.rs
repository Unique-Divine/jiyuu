//! Score each candidate by its weakest keyword match.
use super::store_param::Param;
use rusqlite::Connection;
use std::ffi::{CStr, CString};

pub(super) const DIM: usize = 768;
const TABLE: &str = "SELECT 1 FROM sqlite_master WHERE type='table' AND name='node_vectors' LIMIT 1;";
const TOKEN: &str = "SELECT vector, idf FROM token_vectors WHERE project = ?1 AND token = ?2 LIMIT 1";
const SEARCH: &str = "SELECT n.id, n.name, n.qualified_name, n.file_path, n.label,       cbm_cosine_i8(v.vector, ?1) as score, v.vector FROM node_vectors v INNER JOIN nodes n ON n.id = v.node_id WHERE v.project = ?2 AND n.label IN ('Function','Method','Class','Struct','Interface','Enum','Type','Trait') ORDER BY score DESC, n.id ASC LIMIT ?3";

pub(super) struct Candidate {
    pub id: i64,
    pub fields: [CString; 4],
    pub score: f64,
}

struct Keyword {
    vector: [u8; DIM],
    norm: f64,
}

fn dot(a: &[u8], b: &[u8]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(&a, &b)| i32::from(a as i8) * i32::from(b as i8))
        .sum::<i32>() as f64
}

fn keyword(
    db: &Connection,
    project: Param<'_>,
    token: &CStr,
    sparse: fn(&CStr) -> [f32; DIM],
) -> Option<Keyword> {
    let values = db
        .query_row(TOKEN, (project, Param::Text(token.to_bytes())), |row| {
            let data = row.get_ref(0)?.as_bytes()?;
            Ok((data.len() == DIM).then(|| {
                std::array::from_fn(|i| f32::from(data[i] as i8) / 127.0)
            }))
        })
        .ok()
        .flatten()
        .unwrap_or_else(|| sparse(token));
    let magnitude = values.iter().fold(0.0f32, |sum, v| sum + v * v).sqrt();
    if magnitude < 1e-10 {
        return None;
    }
    let inv = 1.0 / magnitude;
    let vector =
        values.map(|v| (v * inv * 127.0).clamp(-127.0, 127.0) as i8 as u8);
    Some(Keyword {
        norm: dot(&vector, &vector).sqrt(),
        vector,
    })
}

fn score(node: &[u8], keywords: &[Keyword]) -> f64 {
    if node.len() != DIM {
        return 0.0;
    }
    let norm = dot(node, node).sqrt();
    keywords.iter().fold(1.0, |lowest, k| {
        let denom = k.norm * norm;
        lowest.min(if denom > 1e-10 {
            dot(node, &k.vector) / denom
        } else {
            0.0
        })
    })
}

fn field(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<CString> {
    let data = row.get_ref(index)?.as_bytes_or_null()?.unwrap_or_default();
    Ok(CString::new(
        data.split(|b| *b == 0).next().unwrap_or_default(),
    )?)
}

pub(super) fn search<'a>(
    db: &Connection,
    project: &CStr,
    words: impl Iterator<Item = &'a CStr>,
    limit: i32,
    sparse: fn(&CStr) -> [f32; DIM],
    done: fn(usize, i32, usize),
) -> rusqlite::Result<Option<Vec<Candidate>>> {
    if !db.prepare(TABLE)?.exists([])? {
        return Ok(None);
    }
    let project = Param::Text(project.to_bytes());
    let keywords: Vec<_> = words
        .filter(|w| !w.is_empty())
        .filter_map(|w| keyword(db, project, w, sparse))
        .take(32)
        .collect();
    let Some(first) = keywords.first() else {
        return Ok(Some(Vec::new()));
    };
    let limit = if limit > 0 { limit } else { 16 };
    let mut fetch = limit.saturating_mul(5);
    let mut stmt = db.prepare(SEARCH)?;
    loop {
        let mut rows = stmt.query((first.vector.as_slice(), project, fetch))?;
        let mut candidates = Vec::new();
        let mut ceiling = 0.0;
        while let Some(row) = rows.next()? {
            ceiling = row.get::<_, Option<f64>>(5)?.unwrap_or_default();
            let node = row.get_ref(6)?.as_bytes_or_null()?.unwrap_or_default();
            candidates.push(Candidate {
                id: row.get(0)?,
                fields: [
                    field(row, 1)?,
                    field(row, 2)?,
                    field(row, 3)?,
                    field(row, 4)?,
                ],
                score: score(node, &keywords),
            });
        }
        candidates.sort_unstable_by(|a, b| {
            b.score.total_cmp(&a.score).then(a.id.cmp(&b.id))
        });
        // The first keyword bounds every omitted score. Ties can still win by ID.
        if candidates.len() < fetch as usize
            || fetch == i32::MAX
            || candidates[limit as usize - 1].score > ceiling
        {
            done(keywords.len(), fetch, candidates.len());
            candidates.truncate(limit as usize);
            return Ok(Some(candidates));
        }
        fetch = fetch.saturating_mul(2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ranking_uses_the_weakest_keyword() {
        let mut a = [0; DIM];
        a[0] = 1;
        let mut b = [0; DIM];
        b[1] = 1;
        let words = [
            Keyword {
                vector: a,
                norm: 1.0,
            },
            Keyword {
                vector: b,
                norm: 1.0,
            },
        ];
        assert_eq!(score(&a, &words), 0.0);
        let mut together = a;
        together[1] = 1;
        assert!(
            (score(&together, &words) - std::f64::consts::FRAC_1_SQRT_2).abs()
                < 1e-12
        );
        together[0] = 255;
        assert!(score(&together, &words) < 0.0);
        assert_eq!(score(&together[..DIM - 1], &words), 0.0);
    }
}
