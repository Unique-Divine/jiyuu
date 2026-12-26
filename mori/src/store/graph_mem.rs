//! Compressed adjacency in both directions for one published generation.
//! A failed build leaves the caller on the SQL path.
use rusqlite::Connection;
use std::collections::HashSet;

const LIMIT: usize = i32::MAX as usize - 1;
pub fn bounds(db: &Connection) -> Option<(usize, usize)> {
    let (nodes, edges) = db
        .query_row(
            "SELECT (SELECT max(id) FROM nodes), (SELECT max(id) FROM edges);",
            [],
            |row| {
                Ok((
                    row.get::<_, Option<u32>>(0)?.unwrap_or_default() as usize,
                    row.get::<_, Option<u32>>(1)?.unwrap_or_default() as usize,
                ))
            },
        )
        .ok()?;
    (nodes < LIMIT && edges < LIMIT).then_some((nodes, edges))
}
pub fn estimate(max_id: usize, edges: usize) -> Option<usize> {
    (max_id + 2)
        .checked_mul(8)?
        .checked_add(edges.checked_mul(10)?)
}
#[derive(Default)]
struct Adjacency {
    offsets: Vec<u32>,
    neighbors: Vec<u32>,
    types: Vec<u8>,
}
fn resize<T: Copy>(v: &mut Vec<T>, n: usize, value: T) -> Option<()> {
    if n > v.len() {
        v.try_reserve_exact(n - v.len()).ok()?;
        v.resize(n, value);
    }
    Some(())
}
impl Adjacency {
    fn incoming(&self) -> Option<Self> {
        let mut rev = Self::default();
        resize(&mut rev.offsets, self.offsets.len(), 0)?;
        resize(&mut rev.neighbors, self.neighbors.len(), 0)?;
        resize(&mut rev.types, self.types.len(), 0)?;
        for &id in &self.neighbors {
            rev.offsets[id as usize + 1] += 1;
        }
        for i in 1..rev.offsets.len() {
            rev.offsets[i] += rev.offsets[i - 1];
        }
        // Fill backwards so the offsets become starts again after the shift.
        for src in (0..self.offsets.len() - 1).rev() {
            for i in (self.offsets[src]..self.offsets[src + 1]).rev() {
                let dst = self.neighbors[i as usize] as usize;
                rev.offsets[dst + 1] -= 1;
                let pos = rev.offsets[dst + 1] as usize;
                rev.neighbors[pos] = src as u32;
                rev.types[pos] = self.types[i as usize];
            }
        }
        rev.offsets.rotate_left(1);
        *rev.offsets.last_mut()? = self.neighbors.len() as u32;
        Some(rev)
    }
    fn matching(&self, id: u32, mask: u64) -> impl Iterator<Item = u32> + '_ {
        let i = id as usize;
        (self.offsets[i]..self.offsets[i + 1]).filter_map(move |j| {
            let k = j as usize;
            (mask & (1u64 << self.types[k]) != 0).then_some(self.neighbors[k])
        })
    }
}

pub struct Graph {
    out: Adjacency,
    incoming: Adjacency,
    names: Vec<Vec<u8>>,
    pub bytes: usize,
    pub charge: Option<crate::store_graph_mem_ffi::Charge>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Distance {
    pub id: i64,
    pub hop: i32,
}

impl Graph {
    pub fn build(
        db: &Connection,
        (mut max_id, cap): (usize, usize),
        path_len: usize,
    ) -> Option<Self> {
        let mut out = Adjacency::default();
        out.offsets.try_reserve_exact(max_id + 2).ok()?;
        out.neighbors.try_reserve_exact(cap).ok()?;
        out.types.try_reserve_exact(cap).ok()?;
        let mut names: Vec<Vec<u8>> = Vec::new();
        names.try_reserve_exact(64).ok()?;
        let mut stmt=db.prepare("SELECT source_id, target_id, type FROM edges ORDER BY source_id, target_id, type;").ok()?;
        let mut rows = stmt.query([]).ok()?;
        let mut previous = 0;
        let mut last = 0;
        while let Some(row) = rows.next().ok()? {
            let src = row.get::<_, u32>(0).ok()? as usize;
            let dst = row.get::<_, u32>(1).ok()? as usize;
            let name = row.get_ref(2).ok()?.as_bytes().ok()?;
            if src >= LIMIT
                || dst >= LIMIT
                || src < previous
                || out.neighbors.len() >= LIMIT
            {
                return None;
            }
            if names.get(last).is_none_or(|s| s != name) {
                last = if let Some(i) = names.iter().position(|s| s == name) {
                    i
                } else {
                    if names.len() == 64 {
                        return None;
                    }
                    let mut key = Vec::new();
                    key.try_reserve_exact(name.len()).ok()?;
                    key.extend(name);
                    names.push(key);
                    names.len() - 1
                };
            }
            resize(&mut out.offsets, src + 1, out.neighbors.len() as u32)?;
            out.neighbors.try_reserve(1).ok()?;
            out.types.try_reserve(1).ok()?;
            out.neighbors.push(dst as u32);
            out.types.push(last as u8);
            max_id = max_id.max(src).max(dst);
            previous = src;
        }
        resize(&mut out.offsets, max_id + 2, out.neighbors.len() as u32)?;
        out.neighbors.shrink_to_fit();
        out.types.shrink_to_fit();
        let incoming = out.incoming()?;
        let bytes = estimate(max_id, out.neighbors.len())?
            + names.iter().map(|s| s.len() + 1).sum::<usize>()
            + size_of::<Self>()
            + names.capacity() * size_of::<Vec<u8>>()
            + path_len
            + 1;
        Some(Self {
            out,
            incoming,
            names,
            bytes,
            charge: None,
        })
    }
    pub fn edges(&self) -> usize {
        self.out.neighbors.len()
    }
    pub fn bit(&self, name: &[u8]) -> u64 {
        self.names
            .iter()
            .position(|s| s == name)
            .map_or(0, |i| 1 << i)
    }
    fn adjacency(&self, id: i64, inbound: bool) -> Option<&Adjacency> {
        (id >= 0 && id < (self.out.offsets.len() - 1) as i64)
            .then_some(if inbound { &self.incoming } else { &self.out })
    }
    pub fn degree(&self, id: i64, inbound: bool, mask: u64) -> i32 {
        self.adjacency(id, inbound)
            .map_or(0, |a| a.matching(id as u32, mask).count() as i32)
    }
    pub fn bfs(
        &self,
        start: i64,
        inbound: bool,
        mask: u64,
        depth: i32,
    ) -> Option<Vec<Distance>> {
        let mut result = Vec::new();
        let Some(adj) = self
            .adjacency(start, inbound)
            .filter(|_| mask != 0 && depth > 0)
        else {
            return Some(result);
        };
        // A cycle may return to the start. Only mark it seen on that return.
        let mut seen = HashSet::new();
        let mut frontier = vec![start as u32];
        let mut next = Vec::new();
        for hop in 1..=depth {
            let first = result.len();
            for id in frontier.drain(..) {
                for target in adj.matching(id, mask) {
                    seen.try_reserve(1).ok()?;
                    if seen.insert(target) {
                        result.try_reserve(1).ok()?;
                        result.push(Distance {
                            id: i64::from(target),
                            hop,
                        });
                        if i64::from(target) != start {
                            next.try_reserve(1).ok()?;
                            next.push(target)
                        }
                    }
                }
            }
            result[first..].sort_unstable_by_key(|d| d.id);
            if next.is_empty() {
                break;
            }
            std::mem::swap(&mut frontier, &mut next);
        }
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cycle_and_dangling_target() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE nodes(id INTEGER); CREATE TABLE edges(id INTEGER PRIMARY KEY,source_id,target_id,type); INSERT INTO edges VALUES(1,2,3,'X'),(2,3,2,'X'),(3,2,7,'X'),(4,2,7,'Y');").unwrap();
        let graph = Graph::build(&db, bounds(&db).unwrap(), 1).unwrap();
        let mask = graph.bit(b"X");
        assert_eq!(graph.degree(7, true, mask), 1);
        assert_eq!(
            graph.bfs(7, true, mask, 4).unwrap(),
            [Distance { id: 2, hop: 1 }, Distance { id: 3, hop: 2 }]
        );
        assert_eq!(
            graph.bfs(2, false, mask, 4).unwrap(),
            [
                Distance { id: 3, hop: 1 },
                Distance { id: 7, hop: 1 },
                Distance { id: 2, hop: 2 }
            ]
        );
    }
}
