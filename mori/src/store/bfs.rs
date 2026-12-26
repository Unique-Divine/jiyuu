//! Bounded walks over the store connection. Trail walks count paths while
//! ordinary walks keep the minimum hop per node.
use super::store_node_reads::{Node, string};
use super::store_param::Param;
use rusqlite::{Connection, params_from_iter};
use std::ffi::{CStr, CString};
type Result<T> = std::result::Result<T, &'static CStr>;

pub(super) struct Query<'a> {
    pub root: i64,
    pub inbound: bool,
    pub kinds: Vec<Param<'a>>,
    pub depth: i32,
    pub limit: i32,
    pub trail: bool,
}
pub(super) struct Edge {
    pub names: [Option<CString>; 4],
    pub source: i64,
    pub target: i64,
}
#[derive(Default)]
pub(super) struct Walk {
    pub nodes: Vec<(Node, i32)>,
    pub edges: Vec<Edge>,
    pub truncated: bool,
    pub edges_truncated: bool,
    pub trail_limit: Option<i32>,
}

fn trail_budget(limit: i32, depth: i32) -> i32 {
    let budget = if limit > 0 { limit } else { 16 };
    let depth = if depth > 0 { depth } else { 16 };
    budget
        .saturating_mul(8)
        .saturating_add(1)
        .max(16)
        .saturating_mul(depth)
        .min(4096)
}

impl Query<'_> {
    fn types(&self) -> String {
        let mut clause = String::new();
        for i in 1..=self.kinds.len() {
            if i > 1 {
                clause.push(',');
            }
            clause.push_str(&format!("?{i}"));
            if clause.len() >= 511 {
                clause.truncate(511);
                break;
            }
        }
        clause
    }
    fn sql(&self, multi: bool) -> String {
        let (join, next) = if self.inbound {
            ("e.target_id = bfs.node_id", "e.source_id")
        } else {
            ("e.source_id = bfs.node_id", "e.target_id")
        };
        let types = self.types();
        let depth = self.depth;
        let root = self.root;
        let probe = self.limit.saturating_add(1);
        if self.trail {
            let budget = trail_budget(self.limit, depth) + 1;
            return format!(
                "WITH RECURSIVE bfs(node_id, hop, edge_path) AS (  SELECT {root}, 0, ''  UNION  SELECT {next}, bfs.hop + 1,         CASE WHEN bfs.edge_path = '' THEN CAST(e.id AS TEXT)              ELSE bfs.edge_path || ',' || e.id END  FROM bfs  JOIN edges e ON {join}  WHERE e.type IN ({types}) AND bfs.hop < {depth}    AND instr(',' || bfs.edge_path || ',', ',' || e.id || ',') = 0  ORDER BY 2 DESC, 1 ASC, 3 ASC  LIMIT {budget})SELECT DISTINCT n.id, n.project, n.label, n.name, n.qualified_name, n.file_path, n.start_line, n.end_line, n.properties, bfs.hop, (SELECT count(*) FROM bfs) FROM bfs JOIN nodes n ON n.id = bfs.node_id WHERE bfs.hop > 0 ORDER BY bfs.hop, n.id LIMIT {probe};"
            );
        }
        if multi {
            return format!(
                "WITH RECURSIVE bfs(node_id, hop) AS (  SELECT id, 0 FROM bfs_seeds  UNION  SELECT {next}, bfs.hop + 1  FROM bfs  JOIN edges e ON {join}  WHERE e.type IN ({types}) AND bfs.hop < {depth})SELECT n.id, n.project, n.label, n.name, n.qualified_name, n.file_path, n.start_line, n.end_line, n.properties, MIN(bfs.hop) AS hop FROM bfs JOIN nodes n ON n.id = bfs.node_id WHERE bfs.hop > 0 AND bfs.node_id NOT IN (SELECT id FROM bfs_seeds) GROUP BY n.id ORDER BY hop, n.id LIMIT {probe};"
            );
        }
        format!(
            "WITH RECURSIVE bfs(node_id, hop) AS (  SELECT {root}, 0  UNION  SELECT {next}, bfs.hop + 1  FROM bfs  JOIN edges e ON {join}  WHERE e.type IN ({types}) AND bfs.hop < {depth})SELECT n.id, n.project, n.label, n.name, n.qualified_name, n.file_path, n.start_line, n.end_line, n.properties, MIN(bfs.hop) AS hop FROM bfs JOIN nodes n ON n.id = bfs.node_id WHERE bfs.hop > 0 GROUP BY n.id ORDER BY hop, n.id LIMIT {probe};"
        )
    }

    pub fn visit(
        &self,
        db: &Connection,
        seeds: Option<&[i64]>,
        out: &mut Walk,
    ) -> Result<()> {
        let (prepare, scan) = if let Some(ids) = seeds {
            db.execute_batch("CREATE TEMP TABLE IF NOT EXISTS bfs_seeds (id INTEGER PRIMARY KEY);DELETE FROM bfs_seeds;").map_err(|_|c"bfs_multi seeds")?;
            let mut insert = db
                .prepare("INSERT OR IGNORE INTO bfs_seeds(id) VALUES (?1)")
                .map_err(|_| c"bfs_multi seed insert")?;
            for id in ids {
                let _ = insert.execute([id]);
            }
            (c"bfs_multi prepare", c"bfs_multi row scan aborted")
        } else {
            (c"bfs prepare", c"row scan aborted")
        };
        let mut stmt = db
            .prepare(&self.sql(seeds.is_some()))
            .map_err(|_| prepare)?;
        let mut rows = stmt
            .query(params_from_iter(&self.kinds))
            .map_err(|_| scan)?;
        let mut count = 0;
        while let Some(row) = rows.next().map_err(|_| scan)? {
            if out.nodes.len() > self.limit.max(0) as usize {
                break;
            }
            out.nodes.push((
                Node::read(db, row).map_err(|_| scan)?,
                row.get(9).map_err(|_| scan)?,
            ));
            if self.trail {
                count = row.get(10).map_err(|_| scan)?;
            }
        }
        let budget = trail_budget(self.limit, self.depth);
        if count > budget {
            out.trail_limit = Some(budget);
            out.truncated = true;
        }
        self.trim(out);
        Ok(())
    }
    fn trim(&self, out: &mut Walk) {
        let limit = self.limit.max(0) as usize;
        if out.nodes.len() > limit {
            out.nodes.truncate(limit);
            out.truncated = true;
        }
    }
    pub fn hydrate(
        &self,
        db: &Connection,
        hops: &[(i64, i32)],
        out: &mut Walk,
    ) -> Result<()> {
        if hops.is_empty() {
            return Ok(());
        }
        let mut stmt=db.prepare("SELECT id, project, label, name, qualified_name, file_path, start_line, end_line, properties FROM nodes WHERE id = ?1;").map_err(|_|c"prepare")?;
        for &(id, hop) in hops {
            if out.nodes.len() > self.limit as usize {
                break;
            }
            match stmt.query_row([id], |row| Node::read(db, row)) {
                Ok(node) => out.nodes.push((node, hop)),
                Err(rusqlite::Error::QueryReturnedNoRows) => continue,
                Err(_) => return Err(c"bfs node row"),
            }
        }
        self.trim(out);
        Ok(())
    }
    pub fn edges(
        &self,
        db: &Connection,
        limit: i32,
        out: &mut Walk,
    ) -> Result<()> {
        if out.nodes.is_empty() || limit == 0 {
            return Ok(());
        }
        db.execute_batch("CREATE TEMP TABLE IF NOT EXISTS bfs_ids (id INTEGER PRIMARY KEY);DELETE FROM bfs_ids;").map_err(|_|c"bfs edge ids")?;
        let mut insert = db
            .prepare("INSERT OR IGNORE INTO bfs_ids(id) VALUES (?1)")
            .map_err(|_| c"bfs edge ids prepare")?;
        insert
            .execute([self.root])
            .map_err(|_| c"bfs edge root id")?;
        for (node, _) in &out.nodes {
            insert
                .execute([node.id])
                .map_err(|_| c"bfs edge visited id")?;
        }
        drop(insert);
        let types = self.types();
        let suffix = if limit > 0 {
            format!(" LIMIT {}", limit.saturating_add(1))
        } else {
            String::new()
        };
        let sql = format!(
            "SELECT n1.name, n2.name, e.type, e.source_id, e.target_id, e.properties FROM edges e JOIN nodes n1 ON n1.id = e.source_id JOIN nodes n2 ON n2.id = e.target_id WHERE e.source_id IN (SELECT id FROM bfs_ids) AND e.target_id IN (SELECT id FROM bfs_ids) AND e.type IN ({types}) ORDER BY e.source_id, e.target_id, e.type{suffix}"
        );
        let mut stmt = db.prepare(&sql).map_err(|_| c"bfs edges prepare")?;
        let rows = stmt
            .query_map(params_from_iter(&self.kinds), |r| {
                Ok(Edge {
                    names: [
                        string(r, 0)?,
                        string(r, 1)?,
                        string(r, 2)?,
                        string(r, 5)?,
                    ],
                    source: r.get(3)?,
                    target: r.get(4)?,
                })
            })
            .map_err(|_| c"row scan aborted")?;
        for edge in rows {
            out.edges.push(edge.map_err(|_| c"row scan aborted")?);
        }
        if limit > 0 && out.edges.len() > limit as usize {
            out.edges.truncate(limit as usize);
            out.edges_truncated = true;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn budgets_saturate_before_the_probe() {
        assert_eq!(trail_budget(0, 0), 2064);
        assert_eq!(trail_budget(1, 1), 16);
        assert_eq!(trail_budget(i32::MAX, i32::MAX), 4096);
    }
}
